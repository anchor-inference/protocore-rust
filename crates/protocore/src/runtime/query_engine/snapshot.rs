// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073:
//! `QueryEngine.snapshot()` (`:3164-3530`) and `_live_background_task_ids`
//! (`:3532-3541`).
//!
//! The payload is the reference's flat JSON mapping, key for key and in the
//! same order: [`SNAPSHOT_SCHEMA_KEY`] first, `last_heartbeat_ms` at the top
//! level, `verification` only when the lifecycle is not the default one.
//!
//! Every field is read from where the native engine keeps it: the config,
//! the [`EngineState`](super::EngineState), the run state, the stop flag, the
//! engine's clock. A field the native engine does not keep yet is answered
//! with its constructor value only where no native code path can have
//! changed it — every writer of it in the reference sits behind a step the
//! native turn refuses with [`TurnError::Unbuilt`]. Where the native engine
//! may have passed a writer without recording what it wrote, the snapshot
//! refuses loudly instead ([`SnapshotGap`]):
//!
//! * after a model round — the reference's round records the step settings,
//!   the skill catalog block, the tool deferral, the byte-production stall
//!   clock, the recovery budget, the request overhead and the observed
//!   prompt, none of which the native round keeps yet;
//! * with a background pool or a provider chain — reading them is a port
//!   call, and [`SnapshotSource::snapshot`] has no drive context to make it
//!   on;
//! * with `discovered_tools` in the config — the context manager's state;
//! * with a private attribute of the snapshot set by the host on the
//!   instance ([`EngineHost::has_attr`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value};

use super::{QueryEngine, SnapshotSource, TurnError};
use crate::contracts::interrupt::serialise_interrupts;
use crate::contracts::run_state::{
    RunAllowances, RunScopedState, RunWorkLedgerState, SubagentTreeBudgetState,
};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::snapshot::{
    PENDING_INTERRUPTS_SNAPSHOT_KEY, RUN_SCOPED_STATE_SNAPSHOT_KEY, SNAPSHOT_SCHEMA_KEY,
    SNAPSHOT_SCHEMA_VERSION,
};
use crate::contracts::types::ContractModel;
use crate::runtime::deadline_clock::consumed_deadline_seconds;
use crate::runtime::run_work_budget::{RunWorkLedger, mint_run_work_ledger};
use crate::runtime::subagent_budget::SubagentTreeBudget;
use crate::runtime::tool_deferral::{tool_rules_mark, tool_rules_scope};

/// The area that ports what the native turn does not record yet.
const WRITER_AREA: &str = "integration";

/// The private attributes `snapshot()` reads that only the host can have
/// put on the instance while the native engine does not keep them
/// (`engine.<name> = …` on the pin's engine). One set by the host is a value
/// the native snapshot cannot see.
pub const HOST_SNAPSHOT_ATTRS: &[&str] = &[
    "last_observed_prompt_tokens",
    "_request_overhead_tokens_raw",
    "_prompt_anchor",
    "_token_estimate_calibration_model",
    "compaction_state",
    "last_heartbeat_ms",
    "_run_delegated",
    "_pre_terminal_self_verify_used",
    "_self_verify_extra_turns_used",
    "_pre_dispatch_terminal_verify_used",
    "_terminal_candidate",
    "_terminal_candidate_reveto_used",
    "_finalize_prose_gate_used",
    "_pointer_answer_repair_attempts",
    "_pointer_answer_repair_released",
    "_circuit_broken_tools",
    "_circuit_breaker_notified_tools",
    "_circuit_breaker_streak",
    "_tool_precondition_index",
    "_tool_precondition_calls",
    "_tool_precondition_attempts",
    "_tool_precondition_last_error",
    "_pending_read_paths",
    "_pending_reads_satisfied",
    "_pending_reads_abandoned",
    "_pending_reads_forced_attempts",
    "_turns_since_last_byte_adding_mutation",
    "_longfile_forced_appends",
    "_longfile_forced_finalizes",
    "_longfile_active_path",
    "_longfile_active_file_bytes",
    "_longfile_active_file_lines",
    "_longfile_mutation_deltas",
    "_longfile_last_mutation_truncated",
    "_longfile_finalized",
    "_longfile_truncated_paths",
    "_longfile_appends_per_path",
    "_longfile_salvage_seq",
    "_longfile_voluntary_seal_used",
    "_pinned_tool_result_ids",
    "_trimmed_tool_result_ids",
    "_identical_tool_counts",
    "_loop_guard_nudge_count",
    "_steer_queue",
    "_follow_up_queue",
    "_live_thinking_enabled",
    "_live_reasoning_effort",
    "_classified_reasoning_effort",
    "_reasoning_effort_classified",
    "_reasoning_length_cut_count",
    "_reasoning_recovery_thinking_enabled",
    "_reasoning_recovery_effort",
    "_run_settled_emitted",
    "_tool_call_ledger",
    "_tool_call_ledger_seq",
    "_tool_call_ledger_truncated",
    "_soft_stop_cause",
    "_soft_stop_stage",
    "_run_cause",
    "_provider_chain_advances",
    "compact_checkpoint",
    "active_rule_paths",
    "discovered_rules",
    "session_grants",
    "profile_audit",
    "spans",
    "_tool_deferral",
    "_restored_deferred_groups",
    "_tool_group_rules_given",
    "_tool_rules_mark",
    "_skill_catalog_block",
    "_last_request_manifest",
    "_last_step_settings",
    "_verification_lifecycle",
    "open_intents",
    "usage_rows",
    "lanes",
];

/// The fields the reference's model round writes and the native round does
/// not record yet: a snapshot after a round would answer them differently.
pub const ROUND_FIELDS: &[&str] = &[
    "last_step_settings",
    "skill_catalog_block_sha256",
    "deferred_tool_groups",
    "turns_since_last_byte_adding_mutation",
    "run_scoped_state.recovery_budget",
    "request_overhead_tokens_raw",
    "last_observed_prompt_tokens",
    "prompt_anchor",
    "token_estimate_calibration",
    "token_estimate_calibration_model",
];

/// Why a native snapshot cannot be taken honestly yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotGap {
    /// A model round ran; [`ROUND_FIELDS`] were not recorded.
    AfterRound,
    /// `_live_background_task_ids` with a pool: a port call without a drive
    /// context.
    BackgroundPool,
    /// `provider_chain.current_model_name()`: the same.
    ProviderChain,
    /// `context_manager.discovered_tool_state()` of a config that seeds it.
    DiscoveredTools,
    /// A private attribute the snapshot reads, set by the host.
    HostAttribute(&'static str),
}

impl SnapshotGap {
    fn into_error(self) -> TurnError {
        match self {
            SnapshotGap::AfterRound => TurnError::unbuilt(
                WRITER_AREA,
                format!(
                    "engine.snapshot() after a model round: the native round does not record {}",
                    ROUND_FIELDS.join(", ")
                ),
            ),
            SnapshotGap::BackgroundPool => TurnError::unbuilt(
                "resume",
                "engine.snapshot() background_task_ids with a background pool (no drive context for pool.list)",
            ),
            SnapshotGap::ProviderChain => TurnError::unbuilt(
                "resume",
                "engine.snapshot() provider_chain_model_name with a provider chain (no drive context for current_model_name)",
            ),
            SnapshotGap::DiscoveredTools => TurnError::unbuilt(
                "context-manager",
                "engine.snapshot() discovered_tools of a config that seeds them",
            ),
            SnapshotGap::HostAttribute(name) => TurnError::unbuilt(
                "resume",
                format!("engine.snapshot() with {name} set on the instance by the host"),
            ),
        }
    }
}

/// The native `engine.snapshot()`, plugged into the engine as its
/// [`SnapshotSource`] (`EngineSeams::snapshot`). One per engine.
///
/// It remembers that it has seen the engine past a model round: the
/// reference keeps the skill catalog block and the tool deferral across
/// `rearm()`, which resets every counter the native engine could tell a
/// round by, so a snapshot of a re-armed engine that ran a round stays
/// refused too.
#[derive(Debug, Default)]
pub struct EngineSnapshot {
    saw_round: AtomicBool,
}

impl EngineSnapshot {
    pub fn new() -> Self {
        Self::default()
    }

    /// The source as the engine's seam takes it.
    pub fn shared() -> Arc<dyn SnapshotSource> {
        Arc::new(Self::new())
    }
}

impl SnapshotSource for EngineSnapshot {
    fn snapshot(&self, engine: &QueryEngine) -> Result<Value, TurnError> {
        let round = engine.with_state_host(|s| s.wire_round_seq > 0);
        if round {
            self.saw_round.store(true, Ordering::Release);
        }
        if self.saw_round.load(Ordering::Acquire) {
            return Err(SnapshotGap::AfterRound.into_error());
        }
        snapshot(engine).map(Value::Object)
    }
}

/// What makes [`snapshot`] refuse, checked before anything is built.
pub fn snapshot_gap(engine: &QueryEngine) -> Option<SnapshotGap> {
    if engine.with_state_host(|s| s.wire_round_seq > 0) {
        return Some(SnapshotGap::AfterRound);
    }
    let ports = engine.ports();
    if ports.background_pool.is_some() {
        return Some(SnapshotGap::BackgroundPool);
    }
    if ports.provider_chain.is_some() {
        return Some(SnapshotGap::ProviderChain);
    }
    if !engine.config().discovered_tools.is_empty() {
        return Some(SnapshotGap::DiscoveredTools);
    }
    if let Some(host) = engine.host()
        && let Some(name) = HOST_SNAPSHOT_ATTRS.iter().find(|name| host.has_attr(name))
    {
        return Some(SnapshotGap::HostAttribute(name));
    }
    None
}

/// `QueryEngine.snapshot()` (`query_engine.py:3164`): the flat payload, or
/// the loud refusal of a field the native engine cannot answer honestly.
pub fn snapshot(engine: &QueryEngine) -> Result<Map<String, Value>, TurnError> {
    if let Some(gap) = snapshot_gap(engine) {
        return Err(gap.into_error());
    }
    let config = engine.config();
    let rc = config.rc.clone();
    // `self.run_state.ensure_run_work_ledger(self.config.rc)`: resolved
    // before the payload is built.
    let run_state = engine.run_state();
    let allowances = RcAllowances(&rc);
    run_state.with(|data| {
        data.ensure_run_work_ledger(&allowances);
    });
    let now_monotonic = engine.clock().monotonic();
    let (state_fields, history) = engine.with_state_host(|s| {
        (
            StateFields {
                state: s.state.as_str(),
                turn_count: s.turn_count,
                pending_interrupts: serialise_interrupts(&s.pending_interrupts),
                usage: s.total_usage.to_dict(),
                terminal_only_active: s.terminal_only_active,
                terminal_call_forced: s.per_turn.terminal_call_forced,
                terminal_call_forced_attempts: s.per_turn.terminal_call_forced_attempts,
                terminal_call_forced_mode: s.per_turn.terminal_call_forced_mode.clone(),
                run_started_epoch: s.run_started_epoch,
                run_started_monotonic: s.run_started_monotonic,
                live_model_name: s.live_model_name.clone(),
            },
            s.history.clone(),
        )
    });

    let mut out = Map::with_capacity(PAYLOAD_KEYS);
    let mut put = |key: &str, value: Value| {
        out.insert(key.to_owned(), value);
    };
    let opt_str = |value: &Option<String>| value.clone().map_or(Value::Null, Value::String);

    put(SNAPSHOT_SCHEMA_KEY, Value::from(SNAPSHOT_SCHEMA_VERSION));
    put("run_id", Value::from(config.run_id.clone()));
    put("tenant_id", Value::from(config.tenant_id.clone()));
    put("session_id", Value::from(config.session_id.clone()));
    put("subagent_id", opt_str(&config.subagent_id));
    put("parent_run_id", opt_str(&config.parent_run_id));
    put("root_run_id", Value::from(config.root_run_id.clone()));
    put(
        "verification_delivery",
        config
            .verification_delivery
            .map_or(Value::Null, |d| Value::from(d.as_str())),
    );
    put("model_name", Value::from(config.model_name.clone()));
    put(
        "history",
        Value::Array(history.iter().map(ContractModel::to_json).collect()),
    );
    put("state", Value::from(state_fields.state));
    put("turn_count", Value::from(state_fields.turn_count));
    put(
        PENDING_INTERRUPTS_SNAPSHOT_KEY,
        Value::Array(state_fields.pending_interrupts),
    );
    put("usage", Value::Object(state_fields.usage));
    // Written only by a provider count (the stream area) and compaction.
    put("last_observed_prompt_tokens", Value::from(0));
    // Written per request by the request build, refused after a round.
    put("request_overhead_tokens_raw", Value::from(0));
    put("prompt_anchor", Value::Null);
    put(
        "token_estimate_calibration",
        Value::from(rc.token_estimate_calibration),
    );
    // `config.model_name` at construction; rebound only by a model change
    // with a calibration (`set_token_estimate_calibration`), which no native
    // path makes.
    put(
        "token_estimate_calibration_model",
        Value::from(config.model_name.clone()),
    );
    put("compaction", empty_compaction_state());
    put("last_heartbeat_ms", Value::from(0));
    put(
        "terminal_only_active",
        Value::Bool(state_fields.terminal_only_active),
    );
    put(
        "terminal_call_forced",
        Value::Bool(state_fields.terminal_call_forced),
    );
    put(
        "terminal_call_forced_attempts",
        Value::from(state_fields.terminal_call_forced_attempts),
    );
    put(
        "terminal_call_forced_mode",
        opt_str(&state_fields.terminal_call_forced_mode),
    );
    put("run_delegated", Value::Bool(false));
    put(
        "run_started_epoch",
        Value::from(state_fields.run_started_epoch),
    );
    put(
        "run_deadline_elapsed_seconds",
        Value::from(consumed_deadline_seconds(
            state_fields.run_started_monotonic,
            now_monotonic,
        )),
    );
    put("pre_terminal_self_verify_used", Value::Bool(false));
    put("self_verify_extra_turns_used", Value::from(0));
    put("pre_dispatch_terminal_verify_used", Value::Bool(false));
    put("terminal_candidate", Value::Null);
    put("terminal_candidate_reveto_used", Value::Bool(false));
    put("finalize_prose_gate_used", Value::Bool(false));
    put("pointer_answer_repair_attempts", Value::from(0));
    put("pointer_answer_repair_released", Value::Bool(false));
    put("circuit_broken_tools", Value::Array(Vec::new()));
    put("circuit_breaker_notified_tools", Value::Array(Vec::new()));
    put("circuit_breaker_streak", Value::Null);
    put("tool_precondition_index", Value::from(0));
    put("tool_precondition_calls", Value::from(0));
    put("tool_precondition_attempts", Value::from(0));
    put("tool_precondition_last_error", Value::Null);
    put("pending_read_paths", Value::Array(Vec::new()));
    put("pending_reads_satisfied", Value::Array(Vec::new()));
    put("pending_reads_abandoned", Value::Array(Vec::new()));
    put("pending_reads_forced_attempts", Value::from(0));
    put("turns_since_last_byte_adding_mutation", Value::from(0));
    put("longfile_forced_appends", Value::from(0));
    put("longfile_forced_finalizes", Value::from(0));
    put("longfile_active_path", Value::Null);
    put("longfile_active_file_bytes", Value::from(0));
    put("longfile_active_file_lines", Value::from(0));
    put("longfile_mutation_deltas", Value::Array(Vec::new()));
    put("longfile_last_mutation_truncated", Value::Bool(false));
    put("longfile_finalized", Value::Bool(false));
    put("longfile_truncated_paths", Value::Array(Vec::new()));
    put("longfile_appends_per_path", Value::Object(Map::new()));
    put("longfile_salvage_seq", Value::from(0));
    put("longfile_voluntary_seal_used", Value::Bool(false));
    put("pinned_tool_result_ids", Value::Array(Vec::new()));
    // `frozenset(str(i) for i in config.trimmed_tool_result_ids)`, sorted.
    put(
        "trimmed_tool_result_ids",
        Value::Array(
            sorted_unique(config.trimmed_tool_result_ids.iter().cloned())
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
    );
    put("identical_tool_counts", Value::Object(Map::new()));
    put("loop_guard_nudge_count", Value::from(0));
    put("steer_queue", Value::Array(Vec::new()));
    put("follow_up_queue", Value::Array(Vec::new()));
    put("live_model_name", opt_str(&state_fields.live_model_name));
    put("live_thinking_enabled", Value::Null);
    put("live_reasoning_effort", Value::Null);
    put("classified_reasoning_effort", Value::Null);
    put("reasoning_effort_classified", Value::Bool(false));
    put("reasoning_length_cut_count", Value::from(0));
    put("reasoning_recovery_thinking_enabled", Value::Null);
    put("reasoning_recovery_effort", Value::Null);
    put("run_settled_emitted", Value::Bool(false));
    put("tool_call_ledger", Value::Array(Vec::new()));
    put("tool_call_ledger_seq", Value::from(0));
    put("tool_call_ledger_truncated", Value::Bool(false));
    put("soft_stop_cause", Value::Null);
    put("soft_stop_stage", Value::from(""));
    put("run_cause", Value::Null);
    put("has_final_answer", Value::Bool(engine.has_final_answer()));
    put("stop_requested", Value::Bool(engine.stop_requested()));
    // `_live_background_task_ids()` without a pool (a pool is refused above).
    put("background_task_ids", Value::Array(Vec::new()));
    put("provider_chain_advances", Value::from(0));
    // No chain (a chain is refused above).
    put("provider_chain_model_name", Value::Null);
    put(
        RUN_SCOPED_STATE_SNAPSHOT_KEY,
        Value::Object(run_scoped_snapshot(&run_state)),
    );
    put("compact_checkpoint", Value::Null);
    put("active_rule_paths", Value::Array(Vec::new()));
    put("discovered_rules", Value::Array(Vec::new()));
    put("session_grants", Value::Array(Vec::new()));
    put("profile_audit", Value::Array(Vec::new()));
    put("spans", Value::Array(Vec::new()));
    // A config with discovered tools is refused above.
    put("discovered_tools", Value::Array(Vec::new()));
    // Neither a deferral decision nor a restored one before a round.
    put("deferred_tool_groups", Value::Null);
    put("tool_group_rules_given", Value::Array(Vec::new()));
    // `tool_rules_mark(tool_rules_scope(...), key=...)` of `__init__`.
    put(
        "tool_group_rules_mark",
        Value::from(tool_rules_mark(
            &tool_rules_scope(&config.tenant_id, config.tool_rules_session_id.as_deref()),
            &config.tool_rules_mark_key,
        )),
    );
    put("skill_catalog_block_sha256", Value::Null);
    put("last_request_manifest", Value::Null);
    put("last_step_settings", Value::Null);
    // `verification` only when the lifecycle is not the default one; no
    // native path moves it.
    put("open_intents", Value::Array(Vec::new()));
    put("usage_rows", Value::Array(Vec::new()));
    put("lanes", Value::Array(Vec::new()));
    Ok(out)
}

/// The number of top-level keys of the payload (without `verification`).
pub const PAYLOAD_KEYS: usize = 103;

struct StateFields {
    state: &'static str,
    turn_count: i64,
    pending_interrupts: Vec<Value>,
    usage: Map<String, Value>,
    terminal_only_active: bool,
    terminal_call_forced: bool,
    terminal_call_forced_attempts: i64,
    terminal_call_forced_mode: Option<String>,
    run_started_epoch: f64,
    run_started_monotonic: f64,
    live_model_name: Option<String>,
}

/// `CompactionState()` as the snapshot states it: nothing native writes it
/// (compaction is the context manager's, refused by the native turn).
fn empty_compaction_state() -> Value {
    let mut out = Map::new();
    out.insert("retry_count".into(), Value::from(0));
    out.insert("reactive_retry_count".into(), Value::from(0));
    out.insert("summarised_turn_ids".into(), Value::Array(Vec::new()));
    out.insert("blob_refs_created".into(), Value::Array(Vec::new()));
    out.insert("failed_anchor_keys".into(), Value::Object(Map::new()));
    Value::Object(out)
}

/// `run_state.to_snapshot()` (`contracts/run_state.py:266`), with the
/// shared ledger and tree budget read after the run state's lock is let go:
/// both may take a lock of their own at the same level, which must not be
/// taken under it.
fn run_scoped_snapshot(run_state: &RunScopedState) -> Map<String, Value> {
    let (ledger, budget, recovery) = run_state.with(|data| {
        (
            data.run_work_ledger.clone(),
            data.subagent_tree_budget.clone(),
            data.recovery_budget.as_ref().map(|budget| budget.to_dict()),
        )
    });
    let mut out = Map::new();
    out.insert(
        "run_work_ledger".into(),
        ledger.map_or(Value::Null, |ledger| Value::Object(ledger.to_snapshot())),
    );
    out.insert(
        "subagent_tree_budget".into(),
        budget.map_or(Value::Null, |budget| {
            let mut entry = Map::new();
            entry.insert("capacity".into(), Value::from(budget.capacity()));
            entry.insert("in_use".into(), Value::from(budget.in_use()));
            Value::Object(entry)
        }),
    );
    out.insert(
        "recovery_budget".into(),
        recovery.map_or(Value::Null, Value::Object),
    );
    out
}

fn sorted_unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut items: Vec<String> = items.collect();
    items.sort();
    items.dedup();
    items
}

// --- the tree-wide allowances ------------------------------------------
//
// TEMPORARY, until the owner of `runtime/run_work_budget.rs` and
// `runtime/subagent_budget.rs` gives the crate its own `RunAllowances`:
// the least that lets `ensure_run_work_ledger(rc)` mint a ledger and the
// snapshot state it. Nothing here charges a ledger.

/// `mint_run_work_ledger(rc)` and the budgets of `rc`.
struct RcAllowances<'a>(&'a LoopConstants);

impl RunAllowances for RcAllowances<'_> {
    fn mint_run_work_ledger(&self) -> Arc<dyn RunWorkLedgerState> {
        let rc = self.0;
        Arc::new(SharedLedger::new(mint_run_work_ledger(
            Some(rc.max_subagent_runs_per_tree),
            Some(rc.max_total_tokens_per_tree),
        )))
    }

    fn run_work_ledger_from_snapshot(
        &self,
        payload: &Map<String, Value>,
    ) -> Arc<dyn RunWorkLedgerState> {
        Arc::new(SharedLedger::new(RunWorkLedger::from_snapshot(payload)))
    }

    fn subagent_tree_budget(&self, capacity: i64) -> Arc<dyn SubagentTreeBudgetState> {
        Arc::new(TreeBudget(SubagentTreeBudget::shared(capacity, 0)))
    }
}

/// A [`RunWorkLedger`] as the run state holds it. Read-only: the run state
/// reads it under its own lock (the innermost level), so it takes none, and
/// charging it is its owner's.
pub struct SharedLedger(RunWorkLedger);

impl SharedLedger {
    pub fn new(ledger: RunWorkLedger) -> Self {
        Self(ledger)
    }
}

impl std::fmt::Debug for SharedLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedLedger").finish_non_exhaustive()
    }
}

impl RunWorkLedgerState for SharedLedger {
    fn to_snapshot(&self) -> Map<String, Value> {
        match self.0.to_snapshot() {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }
}

#[derive(Debug)]
struct TreeBudget(Arc<SubagentTreeBudget>);

impl SubagentTreeBudgetState for TreeBudget {
    fn capacity(&self) -> i64 {
        self.0.capacity()
    }
    fn in_use(&self) -> i64 {
        self.0.in_use()
    }
}
