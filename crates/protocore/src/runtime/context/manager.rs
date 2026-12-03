// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/manager.py @ ea08fcd.
//!
//! [`ContextManager`] assembles the per-turn [`ContextBundle`] and drives a
//! compaction pass: mask (tier 1), summarise (tier 2), fold (tier 2b), floor,
//! each only while the prompt is still above the pass's target, then the
//! ledger is put back and the pass is charged to its retry budget.
//!
//! The tiers are the crate's ([`crate::runtime::context::compaction`]); a pass
//! reaches them through [`PassTiers`], whose default ([`NativeTiers`]) calls
//! them directly. A test replaces it to make a tier fail, as the reference's
//! tests patch the module attribute.
//!
//! Calls into the host's summariser go through the tiers, on the model the
//! caller builds for the pass ([`CompactionModel`]): its timer runs the
//! summariser deadline from [`LoopConstants`], and a batch of units is one
//! `gather` of the tier, as the reference makes it.

use std::collections::HashSet;
use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::future::BoxFuture;
use indexmap::IndexMap;

use crate::contracts::runtime_constants::{LoopConstants, SharedLoopConstants};
use crate::contracts::skills::SkillBundle;
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::types::{Message, ToolDefinition};
use crate::exec::lock::{Level, LevelLock};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::llm::LlmProvider;
use crate::ports::prompts::PromptTemplateProvider;
use crate::ports::stores::BlobStore;
use crate::runtime::context::budgets::{TokenBudgets, derive_budgets};
use crate::runtime::context::compaction::{
    self as cp, CompactionAttempt, CompactionError, CompactionHistory, CompactionModel,
    CompactionState, CompactionStore, FloorOptions, FloorResult, FoldOptions, Tier1Options,
    Tier1Result, Tier2Options, Tier2Result, Tier3Result, TokenEstimator,
};
use crate::runtime::context::ledger::{
    Ledger, LedgerValueError, is_ledger, is_seeded_message, ledger_from_history,
};
use crate::runtime::token_counting::{LanguageProfile, detect_profile, estimate_tokens};

const LOGGER: &str = "protocore.runtime.context.manager";

/// The most overhead a pass reads. The sums of a pass take it up to four
/// times over, and a prompt this large is over every trigger and floor
/// already, so a host's larger figure (an `int` of any size on the pin) makes
/// the pass see the same comparisons.
const MAX_OVERHEAD_TOKENS: i64 = i64::MAX / 8;

/// Output of [`ContextManager::build_context`] (`ContextBundle`).
#[derive(Clone, Debug)]
pub struct ContextBundle {
    /// The system prompt's sections, in order.
    pub system_prompt_sections: Vec<String>,
    /// The tools advertised.
    pub tools: Vec<ToolDefinition>,
    /// The messages sent.
    pub messages: Vec<Arc<Message>>,
    /// The language the prompt is rendered in.
    pub active_language: String,
    /// The budgets the turn was sized with.
    pub budgets: TokenBudgets,
}

/// A [`ContextBundle`] without the lists its caller handed in
/// ([`ContextManager::context_frame`]).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ContextFrame {
    /// The system prompt's sections, in order.
    pub system_prompt_sections: Vec<String>,
    /// The language the prompt is rendered in.
    pub active_language: String,
    /// The budgets the turn was sized with.
    pub budgets: TokenBudgets,
}

/// `"ru"` or `"en"` by the language profile of the message's text
/// (`detect_active_language`).
pub fn detect_active_language(latest_message: Option<&Message>) -> &'static str {
    let Some(message) = latest_message else {
        return "en";
    };
    let text = message.text();
    if text.is_empty() {
        return "en";
    }
    match detect_profile(&text) {
        LanguageProfile::CyrillicProse | LanguageProfile::CyrillicInJsonEscape => "ru",
        _ => "en",
    }
}

/// One discovered-tool row as [`ContextManager::discovered_tool_state`]
/// writes it and [`ContextManager::restore_discovered_tools`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiscoveredToolRow {
    /// The tool's name.
    pub name: String,
    /// The turn it was last used on.
    pub last_used: i64,
    /// Whether the model called it.
    pub called: bool,
    /// The group it was discovered in, if any.
    pub group: Option<String>,
}

/// A row to restore: a bare name (a host's seed) or a row of the state.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreRow {
    /// A bare tool name, as a host seeds one.
    Name(String),
    /// `name` (absent or not a non-empty string: the row is skipped),
    /// `last_used` (not an int: 0), `group`, and `called` (`None` when the
    /// row does not say: taken as called).
    Row {
        /// The tool's name.
        name: Option<String>,
        /// The turn it was last used on.
        last_used: Option<i64>,
        /// The group it was discovered in.
        group: Option<String>,
        /// Whether the model called it.
        called: Option<bool>,
    },
    /// Anything else: skipped.
    Other,
}

#[derive(Default)]
struct Discovered {
    /// Name -> tick of its last use, in discovery order.
    tools: IndexMap<String, i64>,
    clock: i64,
    called: HashSet<String>,
    groups: IndexMap<String, String>,
}

impl Discovered {
    fn discover(&mut self, name: &str, group: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        self.clock += 1;
        let new = !self.tools.contains_key(name);
        // An existing key keeps its place, as a dict assignment does.
        self.tools.insert(name.to_string(), self.clock);
        if !group.is_empty() {
            self.groups.insert(name.to_string(), group.to_string());
        }
        new
    }
}

/// What one pass works on: the history it compacts, the state it charges
/// and the summariser of its model tiers (`None` runs none).
pub struct PassTarget<'a> {
    /// The history the pass compacts.
    pub history: &'a mut CompactionHistory,
    /// The compaction state it charges.
    pub state: &'a mut CompactionState,
    /// The summariser of the model tiers.
    pub model: Option<&'a CompactionModel>,
}

/// The keyword arguments of one compaction pass.
#[derive(Clone, Debug, Default)]
pub struct PassRequest {
    /// The tenant the pass runs for.
    pub tenant_id: String,
    /// The index from which no message is touched.
    pub protect_tail_from_index: Option<i64>,
    /// Whether the summariser tiers may run.
    pub llm_tiers: bool,
    /// Tokens of the prompt outside the history (system prompt, tools).
    pub overhead_tokens: i64,
    /// Whether the pass answers a context-window refusal rather than the trigger.
    pub reactive: bool,
    /// The whole prompt as the caller measured it (the engine anchors it on
    /// the provider's count); `None` when the caller measured none.
    pub measured_prompt_tokens: Option<i64>,
}

impl PassRequest {
    /// The reference's defaults: model tiers on, nothing protected.
    pub fn new(tenant_id: impl Into<String>) -> Self {
        Self {
            tenant_id: tenant_id.into(),
            llm_tiers: true,
            ..Self::default()
        }
    }
}

/// What a pass hands the tiers it calls: the same arguments the reference
/// passes by keyword.
#[non_exhaustive]
pub struct TierArgs<'a> {
    /// The call's context.
    pub cx: &'a CallCx,
    /// The run's constants.
    pub rc: &'a SharedLoopConstants,
    /// The blob store originals go to.
    pub blob_store: &'a Arc<dyn BlobStore>,
    /// The store and tenant of the pass.
    pub store: &'a CompactionStore,
    /// What the host's tools do.
    pub roles: &'a ToolRoleMap,
}

/// The tiers a pass runs. [`NativeTiers`] calls the crate's; a test puts a
/// failing one in its place ([`ContextManager::with_tiers`]).
pub trait PassTiers: Send + Sync {
    /// Tier 1: truncate old tool results.
    fn tier1<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        threshold: i64,
        options: &'a Tier1Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier1Result, CompactionError>>;

    // The reference's keyword arguments, one each.
    /// Tier 2: summarise old turns.
    fn tier2<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a Tier2Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier2Result, CompactionError>>;

    /// Tier 2b: fold spans of tool traffic.
    fn fold<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a FoldOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier3Result, CompactionError>>;

    /// The floor: drop the oldest messages.
    fn floor<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        free_target_tokens: i64,
        options: &'a FloorOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<FloorResult, CompactionError>>;
}

/// The crate's tiers.
pub struct NativeTiers;

impl PassTiers for NativeTiers {
    fn tier1<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        threshold: i64,
        options: &'a Tier1Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier1Result, CompactionError>> {
        Box::pin(cp::run_tier1_truncation(
            args.cx,
            history,
            args.blob_store.as_ref(),
            &args.store.tenant_id,
            args.rc,
            threshold,
            options,
            ledger,
        ))
    }

    fn tier2<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a Tier2Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier2Result, CompactionError>> {
        Box::pin(cp::run_tier2_summarisation(
            args.cx, history, model, state, args.rc, options, args.store, ledger, args.roles,
        ))
    }

    fn fold<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a FoldOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier3Result, CompactionError>> {
        Box::pin(cp::run_tier3_fold(
            args.cx, history, model, state, args.rc, options, args.store, ledger, args.roles,
        ))
    }

    fn floor<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        free_target_tokens: i64,
        options: &'a FloorOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<FloorResult, CompactionError>> {
        Box::pin(cp::run_floor(
            args.cx,
            history,
            args.rc,
            free_target_tokens,
            options,
            ledger,
            args.roles,
            args.store,
        ))
    }
}

/// Why a pass ended without an attempt to return.
#[derive(Debug, thiserror::Error)]
pub enum PassError {
    /// A cancellation or another `BaseException` from a tier: the reference
    /// catches `Exception` only, so these pass through the pass.
    #[error(transparent)]
    Port(PortError),
    /// `CompactionExhaustedError`, chained to the tier's exception when there
    /// was one. The state has been charged.
    #[error("{message}")]
    Exhausted {
        /// The error text.
        message: String,
        /// The tier's failure it is chained to, when there was one.
        cause: Option<TierFailure>,
    },
}

/// An exception a tier raised and the pass caught.
#[derive(Clone, Debug)]
pub enum TierFailure {
    /// A port's exception (the host's own, when it raised one).
    Port(PortError),
    /// One the crate raised: `(qualified class, message)`.
    Crate(&'static str, String),
}

impl TierFailure {
    /// The exception as `%r` shows it: `RuntimeError('store unavailable')`.
    pub fn repr(&self) -> String {
        let (class, message) = match self {
            TierFailure::Port(error) => {
                let raised = error.raised();
                (raised.class().to_string(), raised.message().to_string())
            }
            TierFailure::Crate(class, message) => ((*class).to_string(), message.clone()),
        };
        let short = class.rsplit('.').next().unwrap_or(&class).to_string();
        format!("{short}({})", py_str_repr(&message))
    }
}

/// How a tier's error is taken by `except Exception`: `Ok` when caught. An
/// `UnbuiltError` is not caught: a tier part not built is not a tier that
/// failed.
fn caught(error: CompactionError) -> Result<TierFailure, PassError> {
    match error {
        CompactionError::Port(error) => match error.swallow_unless_unbuilt() {
            Ok(error) => Ok(TierFailure::Port(error)),
            Err(other) => Err(PassError::Port(other)),
        },
        CompactionError::Pattern { message, .. } => Ok(TierFailure::Crate("re.error", message)),
        CompactionError::Exhausted(message) => Ok(TierFailure::Crate(
            "protocore.runtime.context.compaction.CompactionExhaustedError",
            message,
        )),
        CompactionError::Value(message) => Ok(TierFailure::Crate("builtins.ValueError", message)),
    }
}

/// `repr(str)` as Python writes it.
pub(crate) fn py_str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(dict[str, int])`.
fn py_counts_repr(map: &IndexMap<String, i64>) -> String {
    let items: Vec<String> = map
        .iter()
        .map(|(k, v)| format!("{}: {v}", py_str_repr(k)))
        .collect();
    format!("{{{}}}", items.join(", "))
}

/// Builds the per-turn [`ContextBundle`] and drives compaction
/// (`ContextManager`).
///
/// Stateless across calls for assembly: it reads [`LoopConstants`] fresh and
/// works on the history it is given. The tools the run discovered live here,
/// in discovery order, each with the tick of its last use, and so does the
/// run's own token-estimate cache.
pub struct ContextManager {
    rc: ArcSwap<LoopConstants>,
    blob_store: Arc<dyn BlobStore>,
    compaction_llm: LevelLock<Option<Arc<dyn LlmProvider>>>,
    prompts: Option<Arc<dyn PromptTemplateProvider>>,
    tool_roles: ToolRoleMap,
    discovered: LevelLock<Discovered>,
    token_estimator: TokenEstimator,
    tiers: Arc<dyn PassTiers>,
}

impl ContextManager {
    /// A manager over `blob_store`, the prompts and the host's tool roles.
    pub fn new(
        rc: SharedLoopConstants,
        blob_store: Arc<dyn BlobStore>,
        compaction_llm: Option<Arc<dyn LlmProvider>>,
        prompts: Option<Arc<dyn PromptTemplateProvider>>,
        tool_roles: ToolRoleMap,
    ) -> Self {
        Self {
            rc: ArcSwap::new(rc),
            blob_store,
            compaction_llm: LevelLock::new(Level::Cell, compaction_llm),
            prompts,
            tool_roles,
            discovered: LevelLock::new(Level::Cell, Discovered::default()),
            token_estimator: TokenEstimator::default(),
            tiers: Arc::new(NativeTiers),
        }
    }

    /// The same manager running `tiers` in place of the crate's.
    pub fn with_tiers(mut self, tiers: Arc<dyn PassTiers>) -> Self {
        self.tiers = tiers;
        self
    }

    /// This run's estimate cache (`token_estimator`).
    pub fn token_estimator(&self) -> &TokenEstimator {
        &self.token_estimator
    }

    /// The constants snapshot in force (`rc`).
    pub fn rc(&self) -> SharedLoopConstants {
        self.rc.load_full()
    }

    /// Take a refreshed snapshot (`update_rc`).
    pub fn update_rc(&self, rc: SharedLoopConstants) {
        self.rc.store(rc);
    }

    /// The blob store compaction keeps originals in.
    pub fn blob_store(&self) -> &Arc<dyn BlobStore> {
        &self.blob_store
    }

    /// The prompt templates, when the host gave them.
    pub fn prompts(&self) -> Option<&Arc<dyn PromptTemplateProvider>> {
        self.prompts.as_ref()
    }

    /// What the host's tools do.
    pub fn tool_roles(&self) -> &ToolRoleMap {
        &self.tool_roles
    }

    /// `_compaction_llm`: the summariser, `None` for a run without one.
    pub fn compaction_llm(&self) -> Option<Arc<dyn LlmProvider>> {
        self.compaction_llm.with(|llm| llm.clone())
    }

    /// `manager._compaction_llm = llm`.
    pub fn set_compaction_llm(&self, llm: Option<Arc<dyn LlmProvider>>) {
        self.compaction_llm.with(|slot| *slot = llm);
    }

    // ---- discovered tools ---------------------------------------------------

    /// Load `name` for the rest of the run; `true` when it is new
    /// (`discover_tool`).
    pub fn discover_tool(&self, name: &str, group: &str) -> bool {
        self.discovered.with(|d| d.discover(name, group))
    }

    /// Record a call of `name`, when it is a discovered tool
    /// (`note_tool_used`).
    pub fn note_tool_used(&self, name: &str) {
        self.discovered.with(|d| {
            if d.tools.contains_key(name) {
                d.clock += 1;
                let tick = d.clock;
                d.tools.insert(name.to_string(), tick);
                d.called.insert(name.to_string());
            }
        });
    }

    /// The discovered tools that have been called, in discovery order.
    pub fn called_discovered_tool_names(&self) -> Vec<String> {
        self.discovered.with(|d| {
            d.tools
                .keys()
                .filter(|n| d.called.contains(*n))
                .cloned()
                .collect()
        })
    }

    /// The discovered tools, in the order they were discovered.
    pub fn discovered_tool_names(&self) -> Vec<String> {
        self.discovered.with(|d| d.tools.keys().cloned().collect())
    }

    /// Each discovered tool's last use, as a tick of this run's clock.
    pub fn discovered_tool_last_used(&self) -> IndexMap<String, i64> {
        self.discovered.with(|d| d.tools.clone())
    }

    /// The discovered tools as plain rows, in discovery order.
    pub fn discovered_tool_state(&self) -> Vec<DiscoveredToolRow> {
        self.discovered.with(|d| {
            d.tools
                .iter()
                .map(|(name, tick)| DiscoveredToolRow {
                    name: name.clone(),
                    last_used: *tick,
                    called: d.called.contains(name),
                    group: d.groups.get(name).cloned(),
                })
                .collect()
        })
    }

    /// Put back what [`discovered_tool_state`](Self::discovered_tool_state)
    /// wrote, or a bare name list (`restore_discovered_tools`).
    pub fn restore_discovered_tools(&self, rows: &[RestoreRow], replace: bool) {
        self.discovered.with(|d| {
            if replace {
                *d = Discovered::default();
            }
            for row in rows {
                match row {
                    RestoreRow::Name(name) => {
                        if d.discover(name, "") {
                            d.called.insert(name.clone());
                        }
                    }
                    RestoreRow::Other => {}
                    RestoreRow::Row {
                        name,
                        last_used,
                        group,
                        called,
                    } => {
                        let Some(name) = name.as_ref().filter(|n| !n.is_empty()) else {
                            continue;
                        };
                        let tick = last_used.unwrap_or(0);
                        d.tools.insert(name.clone(), tick);
                        d.clock = d.clock.max(tick);
                        if let Some(group) = group.as_ref().filter(|g| !g.is_empty()) {
                            d.groups.insert(name.clone(), group.clone());
                        }
                        if *called != Some(false) {
                            d.called.insert(name.clone());
                        } else {
                            d.called.remove(name);
                        }
                    }
                }
            }
        });
    }

    /// Unload the least recently used entries over the cap; the tools
    /// unloaded (`evict_discovered_tools`).
    pub fn evict_discovered_tools(&self) -> Vec<String> {
        let cap = self.rc().pinned_tool_max_count.max(0);
        self.discovered.with(|d| {
            let mut entries: IndexMap<String, Vec<String>> = IndexMap::new();
            for name in d.tools.keys() {
                let key = match d.groups.get(name) {
                    Some(group) if !group.is_empty() => format!("group:{group}"),
                    _ => format!("tool:{name}"),
                };
                entries.entry(key).or_default().push(name.clone());
            }
            let excess = entries.len() as i64 - cap;
            if excess <= 0 {
                return Vec::new();
            }
            let mut by_age: Vec<(i64, Vec<String>)> = entries
                .into_values()
                .map(|names| {
                    let newest = names.iter().map(|n| d.tools[n]).max().unwrap_or(0);
                    (newest, names)
                })
                .collect();
            // `sorted` is stable: entries of one age keep discovery order.
            by_age.sort_by_key(|(age, _)| *age);
            let evicted: Vec<String> = by_age
                .into_iter()
                .take(excess as usize)
                .flat_map(|(_, names)| names)
                .collect();
            for name in &evicted {
                d.tools.shift_remove(name);
                d.called.remove(name);
                d.groups.shift_remove(name);
            }
            evicted
        })
    }

    /// The discovered tools loaded as a whole group, each mapped to it.
    pub fn discovered_tool_groups(&self) -> IndexMap<String, String> {
        self.discovered.with(|d| d.groups.clone())
    }

    /// The groups loaded whole and still loaded, in load order.
    pub fn loaded_tool_group_names(&self) -> Vec<String> {
        self.discovered.with(|d| {
            let mut out: IndexMap<String, ()> = IndexMap::new();
            for name in d.tools.keys() {
                if let Some(group) = d.groups.get(name) {
                    out.insert(group.clone(), ());
                }
            }
            out.into_keys().collect()
        })
    }

    // ---- assembly -----------------------------------------------------------

    /// Assemble the context bundle (`build_context`).
    pub fn build_context(
        &self,
        history: &[Arc<Message>],
        tools: &[ToolDefinition],
        skills_loaded: &[SkillBundle],
        system_prompt_sections: &[String],
        skill_index_block: &str,
    ) -> ContextBundle {
        let frame = self.context_frame(
            history.last().map(|m| m.as_ref()),
            skills_loaded,
            system_prompt_sections,
            skill_index_block,
        );
        ContextBundle {
            system_prompt_sections: frame.system_prompt_sections,
            tools: tools.to_vec(),
            messages: history.to_vec(),
            active_language: frame.active_language,
            budgets: frame.budgets,
        }
    }

    /// What `build_context` works out itself - the system prompt sections,
    /// the active language (read off `latest`, the history's last message)
    /// and the budgets - for a caller that keeps the history and the tools
    /// it would hand over, which the bundle only carries back as copies.
    pub fn context_frame(
        &self,
        latest: Option<&Message>,
        skills_loaded: &[SkillBundle],
        system_prompt_sections: &[String],
        skill_index_block: &str,
    ) -> ContextFrame {
        let rc = self.rc();
        let budgets = derive_budgets(&rc);
        let language = detect_active_language(latest);
        let mut sections: Vec<String> = system_prompt_sections.to_vec();
        if !skill_index_block.is_empty() {
            sections.push(skill_index_block.to_string());
        }
        let skills: Vec<(&str, &str)> = skills_loaded
            .iter()
            .map(|b| (b.manifest.name.as_str(), b.body.as_str()))
            .collect();
        sections.extend(loaded_skill_sections(&skills, &budgets, &rc));
        ContextFrame {
            system_prompt_sections: sections,
            active_language: language.to_string(),
            budgets,
        }
    }

    // ---- gates --------------------------------------------------------------

    /// Calibrated estimate of the history (`current_prompt_tokens`).
    pub fn current_prompt_tokens(&self, history: &[Arc<Message>]) -> i64 {
        self.token_estimator.estimate_history(history, &self.rc())
    }

    fn current(
        &self,
        history: &[Arc<Message>],
        overhead_tokens: i64,
        current_tokens: Option<i64>,
    ) -> i64 {
        current_tokens.unwrap_or_else(|| {
            self.current_prompt_tokens(history)
                .saturating_add(overhead_tokens.max(0))
        })
    }

    /// The prompt is over the trigger (`needs_compaction`).
    pub fn needs_compaction(
        &self,
        history: &[Arc<Message>],
        overhead_tokens: i64,
        current_tokens: Option<i64>,
    ) -> bool {
        let budgets = derive_budgets(&self.rc());
        self.current(history, overhead_tokens, current_tokens) > budgets.compaction_trigger_tokens
    }

    /// The prompt is over the emergency cliff (`needs_emergency_compaction`).
    pub fn needs_emergency_compaction(
        &self,
        history: &[Arc<Message>],
        overhead_tokens: i64,
        current_tokens: Option<i64>,
    ) -> bool {
        let budgets = derive_budgets(&self.rc());
        self.current(history, overhead_tokens, current_tokens) > budgets.compaction_emergency_tokens
    }

    /// Whether a proactive pass would find anything its profile may touch
    /// (`has_proactive_work`).
    pub fn has_proactive_work(
        &self,
        history: &[Arc<Message>],
        state: &CompactionState,
        force: bool,
        protect_tail_from_index: Option<i64>,
        llm_tiers: bool,
    ) -> Result<bool, CompactionError> {
        let rc = self.rc();
        let budgets = derive_budgets(&rc);
        if cp::tier1_has_work(
            history,
            &rc,
            budgets.tool_result_truncation_threshold,
            None,
            protect_tail_from_index,
            true,
        )? {
            return Ok(true);
        }
        let seeds_first = self.seeds_first_keep_turns(&rc, false);
        let floor = FloorOptions {
            keep_recent_turns: None,
            protect_tail_from_index,
            compact_seeded_history: false,
            seeds_first_keep_turns: seeds_first,
            seeded_answers_budget_tokens: None,
        };
        if cp::floor_has_work(history, &rc, &floor) {
            return Ok(true);
        }
        if self.compaction_llm().is_none() || !llm_tiers {
            return Ok(false);
        }
        let tier2 = Tier2Options {
            protect_tail_from_index,
            seeds_first_keep_turns: seeds_first,
            retry_failed_units: force,
            ..Tier2Options::default()
        };
        if cp::tier2_has_work(history, state, &rc, &tier2) {
            return Ok(true);
        }
        let fold = FoldOptions {
            keep_recent_turns: None,
            protect_tail_from_index,
            compact_seeded_history: false,
            seeds_first_keep_turns: seeds_first,
        };
        Ok(cp::tier3_has_work(history, &rc, &fold))
    }

    /// How many newest seeded turns a pass leaves whole, or `None` when it
    /// takes none first (`_seeds_first_keep_turns`). Only a routine pass
    /// works through seeded turns first, and only while
    /// `compaction_seeded_turns_first_enabled` is on.
    fn seeds_first_keep_turns(&self, rc: &LoopConstants, reactive: bool) -> Option<i64> {
        if reactive || !rc.compaction_seeded_turns_first_enabled {
            return None;
        }
        Some(rc.compaction_seed_min_keep_turns)
    }

    // ---- passes -------------------------------------------------------------

    /// A routine pass (`run_compaction`). `model` is the summariser for this
    /// pass, built by the caller from [`compaction_llm`](Self::compaction_llm);
    /// `None` runs no model tier, as a manager without a summariser does.
    pub async fn run_compaction(
        &self,
        cx: &CallCx,
        history: &mut CompactionHistory,
        state: &mut CompactionState,
        model: Option<&CompactionModel>,
        request: &PassRequest,
    ) -> Result<CompactionAttempt, PassError> {
        let request = PassRequest {
            reactive: false,
            ..request.clone()
        };
        let target = PassTarget {
            history,
            state,
            model,
        };
        self.pass_with(self.tiers.as_ref(), cx, target, &request, false)
            .await
    }

    /// An emergency pass, units the census wrote off retried
    /// (`force_compaction`).
    pub async fn force_compaction(
        &self,
        cx: &CallCx,
        history: &mut CompactionHistory,
        state: &mut CompactionState,
        model: Option<&CompactionModel>,
        request: &PassRequest,
    ) -> Result<CompactionAttempt, PassError> {
        let target = PassTarget {
            history,
            state,
            model,
        };
        self.pass_with(self.tiers.as_ref(), cx, target, request, true)
            .await
    }

    /// One pass run with `tiers` in place of the manager's own: a routine
    /// one ([`run_compaction`](Self::run_compaction)) or, `forced`, an
    /// emergency one ([`force_compaction`](Self::force_compaction)). A
    /// binding wraps the crate's tiers this way to see what each returned.
    pub async fn pass_with(
        &self,
        tiers: &dyn PassTiers,
        cx: &CallCx,
        target: PassTarget<'_>,
        request: &PassRequest,
        forced: bool,
    ) -> Result<CompactionAttempt, PassError> {
        let label = match (forced, request.reactive) {
            (false, _) => "compaction",
            (true, true) => "reactive force_compaction",
            (true, false) => "force_compaction",
        };
        let request = PassRequest {
            reactive: forced && request.reactive,
            ..request.clone()
        };
        self.run_pass(tiers, cx, target, &request, forced, label)
            .await
    }

    /// Charge one finished pass to its retry budget, at most once
    /// (`_settle_pass`).
    fn settle_pass(
        &self,
        rc: &LoopConstants,
        state: &mut CompactionState,
        attempt: &CompactionAttempt,
        reactive: bool,
        error: Option<TierFailure>,
        label: &str,
    ) -> Result<(), PassError> {
        let progress = attempt.tokens_after < attempt.tokens_before
            || attempt
                .tier1
                .as_ref()
                .is_some_and(|t| t.messages_modified > 0)
            || attempt
                .tier2
                .as_ref()
                .is_some_and(|t| t.turns_summarised > 0)
            || attempt.tier3.as_ref().is_some_and(|t| t.spans_folded > 0)
            || attempt
                .floor
                .as_ref()
                .is_some_and(|f| f.messages_dropped > 0);
        if progress {
            state.reset_retries();
            return Ok(());
        }
        let tried = error.is_some()
            || attempt
                .tier2
                .as_ref()
                .is_some_and(|t| t.units_attempted > 0)
            || attempt
                .tier3
                .as_ref()
                .is_some_and(|t| t.spans_attempted > 0);
        if !tried {
            return Ok(());
        }
        let spent = if reactive {
            state.reactive_retry_count += 1;
            state.reactive_retry_count
        } else {
            state.retry_count += 1;
            state.retry_count
        };
        if spent > rc.compaction_failed_max_retries {
            return Err(PassError::Exhausted {
                message: format!("{label} exhausted retries"),
                cause: error,
            });
        }
        Ok(())
    }

    // One pass of the cascade; its arguments are the reference's keywords.
    async fn run_pass(
        &self,
        tiers: &dyn PassTiers,
        cx: &CallCx,
        target: PassTarget<'_>,
        request: &PassRequest,
        forced: bool,
        label: &str,
    ) -> Result<CompactionAttempt, PassError> {
        let PassTarget {
            history,
            state,
            model,
        } = target;
        let rc = self.rc();
        let budgets = derive_budgets(&rc);
        let overhead = request.overhead_tokens.clamp(0, MAX_OVERHEAD_TOKENS);
        let trigger = budgets.compaction_trigger_tokens;
        let estimator = &self.token_estimator;
        let tokens_before = estimator.estimate_history(history.iter(), &rc);
        let reactive = request.reactive;
        let keep = if reactive {
            Some(rc.compaction_force_keep_recent_turns)
        } else {
            None
        };
        let compact_seeded_history = reactive;
        let seeds_first_keep_turns = self.seeds_first_keep_turns(&rc, reactive);
        // The prompt the gate measured, where the estimate reads lower and
        // the history holds seeded turns: the difference is part of what the
        // pass cannot change.
        let mut overhead = overhead;
        if seeds_first_keep_turns.is_some()
            && let Some(measured) = request.measured_prompt_tokens
            && history.iter().any(|m| is_seeded_message(m))
        {
            overhead = overhead.saturating_add(
                0i64.max(measured.saturating_sub(tokens_before.saturating_add(overhead))),
            );
        }
        let overhead = overhead.min(MAX_OVERHEAD_TOKENS);
        let protect = request.protect_tail_from_index;
        // Working through seeded turns first decides the ORDER in which the
        // tiers take spans, not how much they take: the target is measured
        // with every seeded turn counted as fixed.
        let fixed_tokens = |open: &HashSet<usize>| -> Result<i64, PassError> {
            // The seed's unmasked newest turn is protected seeded history, but
            // it gives its full-minus-masked size back first
            // (remask_seeded_turns): that part is not fixed.
            let mut fixed = overhead;
            for (idx, message) in history.iter().enumerate() {
                if open.contains(&idx) {
                    continue;
                }
                fixed += estimator.estimate_message(message, &rc);
                if cp::is_seeded_full(message) {
                    fixed -=
                        cp::remask_surplus_tokens([message], &rc).map_err(masked_form_error)?;
                }
            }
            Ok(fixed)
        };
        let fixed = fixed_tokens(&cp::removable_indices(
            history,
            &rc,
            &FloorOptions {
                keep_recent_turns: keep,
                protect_tail_from_index: protect,
                compact_seeded_history,
                ..FloorOptions::default()
            },
        ))?;
        // Seeded spans a routine pass may take are removable history for the
        // model-tier test below and for the aim when the fixed part reaches
        // the trigger. The answers it leaves as said are part of what it
        // cannot change, but only as many as the room under the trigger
        // allows, less the margin it aims below it.
        let mut fixed_reach = fixed;
        let mut answers_budget: Option<i64> = None;
        if seeds_first_keep_turns.is_some() {
            let reach = |answers: Option<i64>| -> Result<i64, PassError> {
                fixed_tokens(&cp::removable_indices(
                    history,
                    &rc,
                    &FloorOptions {
                        keep_recent_turns: keep,
                        protect_tail_from_index: protect,
                        seeds_first_keep_turns,
                        seeded_answers_budget_tokens: answers,
                        ..FloorOptions::default()
                    },
                ))
            };
            let budget = 0i64.max(
                trigger
                    - (trigger as f64 * rc.compaction_seeded_target_margin_ratio) as i64
                    - reach(Some(0))?,
            );
            answers_budget = Some(budget);
            fixed_reach = reach(answers_budget)?;
        }
        let ceiling = trigger.min(tokens_before + overhead);
        let mut target = 1i64
            .max(fixed + ((0i64.max(ceiling - fixed)) as f64 * rc.compaction_target_ratio) as i64);
        if fixed_reach < fixed && fixed >= trigger {
            // The seeded turns are what keeps the fixed part at the trigger,
            // and they are taken first: the pass aims a margin under the
            // trigger.
            let margin = (trigger as f64 * rc.compaction_seeded_target_margin_ratio) as i64;
            target = 1i64.max(fixed_reach).max(trigger - margin);
        }
        let model_tiers = request.llm_tiers && (forced || reactive || fixed_reach < trigger);
        if request.llm_tiers && !model_tiers {
            tracing::warn!(
                target: LOGGER,
                "DIAG compaction.summariser_skipped fixed={fixed_reach} trigger={trigger} — the part of the prompt a pass cannot change is at or over the trigger"
            );
        }
        let mut attempt = CompactionAttempt {
            tokens_before,
            prompt_before: tokens_before + overhead,
            trigger_tokens: trigger,
            configured_trigger_tokens: budgets.configured_trigger_tokens,
            trigger_limited_by: budgets.trigger_limited_by.clone(),
            target_tokens: target,
            fixed_tokens: fixed,
            ..CompactionAttempt::default()
        };
        // `ledger_from_history` raises on a ledger a value of which `int()`
        // refuses; the pass is not told of it as a tier's failure.
        let mut ledger =
            ledger_from_history(history.iter().map(|m| m.as_ref())).map_err(|error| {
                PassError::Port(match error {
                    LedgerValueError::Value(text) => {
                        PortError::exception(["builtins.ValueError", "builtins.Exception"], text)
                    }
                    LedgerValueError::Type(text) => {
                        PortError::exception(["builtins.TypeError", "builtins.Exception"], text)
                    }
                })
            })?;
        let ledger_before: i64 = history
            .iter()
            .filter(|m| is_ledger(m))
            .map(|m| estimator.estimate_message(m, &rc))
            .sum();
        let need = |history: &CompactionHistory, ledger: &Ledger| -> i64 {
            let growth = if ledger.is_empty() {
                0
            } else {
                0i64.max(estimate_tokens(&ledger.render(&rc, None), &rc) - ledger_before)
            };
            estimator.estimate_history(history.iter(), &rc) + overhead + growth - target
        };

        let store = CompactionStore {
            blob_store: Some(self.blob_store.clone()),
            tenant_id: request.tenant_id.clone(),
        };
        let args = TierArgs {
            cx,
            rc: &rc,
            blob_store: &self.blob_store,
            store: &store,
            roles: &self.tool_roles,
        };
        let mut tier_error: Option<TierFailure> = None;
        // The seed's unmasked newest turn gives way before anything else, as
        // far as the pass needs and oldest first. It lies before the run's
        // own messages, so the protected tail index moves up by what it
        // removed, for every tier after it.
        let remask = cp::remask_seeded_turns(history, &rc, Some(0i64.max(need(history, &ledger))))
            .map_err(masked_form_error)?;
        let protect = protect.map(|index| 0i64.max(index - remask.messages_removed));

        let tier1_options = Tier1Options {
            keep_recent_turns: keep,
            protect_tail_from_index: protect,
            mask_by_age: true,
            free_target_tokens: Some(0i64.max(need(history, &ledger))),
        };
        match tiers
            .tier1(
                &args,
                history,
                budgets.tool_result_truncation_threshold,
                &tier1_options,
                Some(&mut ledger),
            )
            .await
        {
            Ok(mut result) => {
                state
                    .blob_refs_created
                    .extend(result.blob_refs_created.iter().cloned());
                result.tokens_freed += remask.tokens_freed;
                result.messages_modified += remask.messages_modified;
                attempt.tier1 = Some(result);
            }
            Err(error) => {
                let failure = caught(error)?;
                tracing::warn!(
                    target: LOGGER,
                    "compaction tier 1 failed; the pass continues (err={})",
                    failure.repr()
                );
                tier_error = Some(failure);
                attempt.tier1 = Some(Tier1Result::default());
            }
        }

        if model_tiers && let Some(model) = model {
            let free = need(history, &ledger);
            if free > 0 {
                let options = Tier2Options {
                    keep_recent_turns: keep,
                    protect_tail_from_index: protect,
                    free_target_tokens: Some(free),
                    compact_seeded_history,
                    seeds_first_keep_turns,
                    seeded_answers_budget_tokens: answers_budget,
                    retry_failed_units: forced,
                };
                match tiers
                    .tier2(&args, history, model, state, &options, Some(&mut ledger))
                    .await
                {
                    Ok(result) => attempt.tier2 = Some(result),
                    Err(error) => {
                        let failure = caught(error)?;
                        tracing::warn!(
                            target: LOGGER,
                            "compaction tier 2 failed; the pass continues (err={})",
                            failure.repr()
                        );
                        tier_error = tier_error.or(Some(failure));
                        attempt.tier2 = Some(Tier2Result::default());
                    }
                }
            }
        }

        if model_tiers && need(history, &ledger) > 0 {
            attempt.tier3 = self
                .fold(
                    tiers,
                    &args,
                    PassTarget {
                        history: &mut *history,
                        state: &mut *state,
                        model,
                    },
                    FoldOptions {
                        keep_recent_turns: keep,
                        protect_tail_from_index: protect,
                        compact_seeded_history,
                        seeds_first_keep_turns,
                    },
                    &mut ledger,
                )
                .await?;
        }

        let floor_line = if forced { target } else { trigger };
        if estimator.estimate_history(history.iter(), &rc) + overhead > floor_line {
            let ledger_room = 0i64.max(ledger.budget(&rc) - ledger_before);
            let free =
                estimator.estimate_history(history.iter(), &rc) + overhead + ledger_room - target;
            let options = FloorOptions {
                keep_recent_turns: keep,
                protect_tail_from_index: protect,
                compact_seeded_history,
                seeds_first_keep_turns,
                seeded_answers_budget_tokens: answers_budget,
            };
            match tiers
                .floor(&args, history, free, &options, Some(&mut ledger))
                .await
            {
                Ok(result) => attempt.floor = Some(result),
                Err(error) => {
                    let failure = caught(error)?;
                    tracing::warn!(
                        target: LOGGER,
                        "compaction floor failed; the pass continues (err={})",
                        failure.repr()
                    );
                    tier_error = tier_error.or(Some(failure));
                }
            }
        }

        attempt.ledger_tokens = cp::place_ledger(history, &ledger, &rc, protect);
        attempt.tokens_after = estimator.estimate_history(history.iter(), &rc);
        attempt.prompt_after = attempt.tokens_after + overhead;
        // A target at or above the trigger (the fixed part holds the prompt
        // there) is not a result to be glad of: the pass is judged against
        // the trigger first.
        attempt.outcome =
            if attempt.prompt_after <= trigger && attempt.tokens_after >= attempt.tokens_before {
                // Nothing was freed: not a result to be glad of either.
                "unchanged"
            } else if attempt.prompt_after <= target.min(trigger) {
                "below_target"
            } else if attempt.prompt_after <= trigger {
                "below_trigger"
            } else if attempt.floor.as_ref().is_some_and(|f| f.reached) {
                "at_floor"
            } else if attempt.tokens_after < attempt.tokens_before {
                "above_trigger"
            } else {
                "unchanged"
            }
            .to_string();
        log_pass(label, &attempt, trigger, target);
        self.settle_pass(&rc, state, &attempt, reactive, tier_error, label)?;
        Ok(attempt)
    }

    /// Tier 2b, after tier 2 in both cascades (`_fold`). `None` when there
    /// is no summariser or the fold is switched off; a fold that raised
    /// reports one attempted span.
    async fn fold(
        &self,
        tiers: &dyn PassTiers,
        args: &TierArgs<'_>,
        target: PassTarget<'_>,
        options: FoldOptions,
        ledger: &mut Ledger,
    ) -> Result<Option<Tier3Result>, PassError> {
        let PassTarget {
            history,
            state,
            model,
        } = target;
        let Some(model) = model else {
            return Ok(None);
        };
        if !args.rc.compaction_fold_enabled {
            return Ok(None);
        }
        match tiers
            .fold(args, history, model, state, &options, Some(ledger))
            .await
        {
            Ok(result) => Ok(Some(result)),
            Err(error) => {
                let failure = caught(error)?;
                tracing::warn!(
                    target: LOGGER,
                    "tier3 fold failed; skipping (err={})",
                    failure_str(&failure)
                );
                Ok(Some(Tier3Result {
                    spans_attempted: 1,
                    ..Tier3Result::default()
                }))
            }
        }
    }
}

/// A seed's masked form `Message.model_validate` refuses, raised out of the
/// pass as the reference's `remask_seeded_turns` call lets it through.
fn masked_form_error(error: cp::MaskedFormError) -> PassError {
    PassError::Port(error.into_port_error())
}

/// `str(exc)`: the message alone.
fn failure_str(failure: &TierFailure) -> String {
    match failure {
        TierFailure::Port(error) => error.raised().message().to_string(),
        TierFailure::Crate(_, message) => message.clone(),
    }
}

fn log_pass(label: &str, attempt: &CompactionAttempt, trigger: i64, target: i64) {
    let dash = || "-".to_string();
    tracing::warn!(
        target: LOGGER,
        "DIAG compaction.pass label={label} outcome={} prompt={}->{} trigger={trigger} target={target} t1_freed={} t1_aged={} t2={}/{} t2_fail={} fold={} floor={} ledger={}",
        attempt.outcome,
        attempt.prompt_before,
        attempt.prompt_after,
        attempt.tier1.as_ref().map_or(0, |t| t.tokens_freed),
        attempt.tier1.as_ref().map_or(0, |t| t.masked_by_age),
        attempt
            .tier2
            .as_ref()
            .map_or_else(dash, |t| t.turns_summarised.to_string()),
        attempt
            .tier2
            .as_ref()
            .map_or_else(dash, |t| t.units_attempted.to_string()),
        attempt
            .tier2
            .as_ref()
            .map_or_else(|| "{}".to_string(), |t| py_counts_repr(&t.failures)),
        attempt
            .tier3
            .as_ref()
            .map_or_else(dash, |t| t.spans_folded.to_string()),
        attempt
            .floor
            .as_ref()
            .map_or_else(dash, |f| f.messages_dropped.to_string()),
        attempt.ledger_tokens,
    );
}

/// Layer 3 of [`ContextManager::build_context`]: each loaded skill
/// (`(name, body)`) as a section, its body capped by characters to its share
/// of the loaded-skills budget.
pub fn loaded_skill_sections(
    skills_loaded: &[(&str, &str)],
    budgets: &TokenBudgets,
    rc: &LoopConstants,
) -> Vec<String> {
    if skills_loaded.is_empty() {
        return Vec::new();
    }
    let per_run = rc.max_skills_per_run;
    let max_per_skill = 1i64.max(py_floordiv(
        budgets.loaded_skills_budget_tokens,
        per_run.max(1),
    ));
    let budget_chars = max_per_skill * rc.skill_body_chars_per_token;
    py_head(skills_loaded, per_run)
        .iter()
        .map(|(name, body)| {
            let body = if (body.chars().count() as i64) > budget_chars {
                let mut cut: String = py_char_head(body, budget_chars);
                cut.push('…');
                cut
            } else {
                body.to_string()
            };
            format!("<loaded-skill name=\"{name}\">\n{body}\n</loaded-skill>")
        })
        .collect()
}

/// `a // b` for ints.
fn py_floordiv(a: i64, b: i64) -> i64 {
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

/// `items[:n]`.
fn py_head<T>(items: &[T], n: i64) -> &[T] {
    let len = items.len() as i64;
    let end = if n >= 0 { n.min(len) } else { (len + n).max(0) };
    &items[..end as usize]
}

/// `text[:n]` by code points.
fn py_char_head(text: &str, n: i64) -> String {
    let len = text.chars().count() as i64;
    let end = if n >= 0 { n.min(len) } else { (len + n).max(0) };
    text.chars().take(end as usize).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_quotes_as_python() {
        assert_eq!(py_str_repr("a"), "'a'");
        assert_eq!(py_str_repr("it's"), "\"it's\"");
        assert_eq!(py_str_repr("a\nb"), "'a\\nb'");
    }

    #[test]
    fn floordiv_rounds_down() {
        assert_eq!(py_floordiv(7, 2), 3);
        assert_eq!(py_floordiv(-7, 2), -4);
    }
}
