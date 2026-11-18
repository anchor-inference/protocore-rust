// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: building a request.
//!
//! [`build_llm_request`] (`query.py:1693`) is the one place every provider
//! call is assembled. [`OutboundPipeline`] is the history view a request is
//! built from (`_llm_history`, `query.py:1159`): the reference rewrites the
//! view in a chain of passes, each producing a new list; here every pass is a
//! [`ViewStage`] whose decisions are made once over the whole history
//! ([`ViewStage::plan`]), and the messages then go through every stage in a
//! single walk, each stage seeing the previous one's message as a `Cow`. A
//! message no stage rewrites is the history's own `Arc`, never copied; a
//! message several stages rewrite is copied once.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;
use std::sync::Arc;
use std::sync::Weak;

use serde_json::{Map, Value};

use crate::contracts::llm::{CacheBreakpoint, LLMObservabilityContext, LLMRequest};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::turn_context::VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY;
use crate::contracts::types::{ContentBlock, Message, ToolDefinition, ToolResultBlock};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::compact_checkpoint::apply_checkpoint;
use crate::runtime::query_engine::QueryEngine;
use crate::runtime::result_eviction::{
    CloneWithout, CloneWithoutContent, EvictionPlan, Render, evicted_history,
};
use crate::runtime::stale_result_trim::trim_stale_results;
use crate::runtime::tool_image_retention::{ImageRetentionPlan, retain_recent_tool_images_in};
use crate::runtime::tool_result_split::{project_result_content, py_len, split_plan};

/// The arguments of [`build_llm_request`] (`build_llm_request(*, ...)`).
#[derive(Clone, Debug, Default)]
pub struct RequestArgs {
    /// The model to call.
    pub model: String,
    /// The messages to send.
    pub messages: Vec<Arc<Message>>,
    /// The output token limit.
    pub max_tokens: i64,
    /// The tools to advertise.
    pub tools: Vec<ToolDefinition>,
    /// The sampling temperature; `None` is the provider's.
    pub temperature: Option<f64>,
    /// Whether extended thinking is on; `None` leaves it to the provider.
    pub thinking_enabled: Option<bool>,
    /// The reasoning effort asked for.
    pub reasoning_effort: Option<String>,
    /// The tool the model must call, when one is forced.
    pub forced_tool_choice: Option<String>,
    /// Whether the model must call some tool.
    pub tool_choice_required: bool,
    /// The response format, when one is required.
    pub response_format: Option<Map<String, Value>>,
    /// Where the prompt-cache breakpoints go.
    pub cache_breakpoints: Option<Vec<CacheBreakpoint>>,
    /// How many trailing messages change on every request and stay after the last breakpoint.
    pub volatile_suffix_messages: i64,
    /// Correlation metadata of the call.
    pub observability: Option<LLMObservabilityContext>,
}

/// `ValueError` of [`build_llm_request`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "thinking_enabled and reasoning_effort must be given together: the effort bounds the requested chain of thought"
)]
pub struct UnpairedThinking;

/// Assemble the one request every provider call is made of
/// (`build_llm_request`). Keys land in `extra` only when supplied; a named
/// forced tool wins over `tool_choice_required`. The messages are moved in,
/// not copied.
pub fn build_llm_request(args: RequestArgs) -> Result<LLMRequest, UnpairedThinking> {
    if args.thinking_enabled.is_some() != args.reasoning_effort.is_some() {
        return Err(UnpairedThinking);
    }
    let mut extra = Map::new();
    if let Some(breakpoints) = &args.cache_breakpoints {
        extra.insert(
            "cache_breakpoints".into(),
            serde_json::to_value(breakpoints).unwrap_or(Value::Null),
        );
    }
    if let (Some(thinking), Some(effort)) = (args.thinking_enabled, &args.reasoning_effort) {
        extra.insert("enable_thinking".into(), Value::Bool(thinking));
        extra.insert("reasoning_effort".into(), Value::String(effort.clone()));
    }
    if let Some(tool) = &args.forced_tool_choice {
        extra.insert("forced_tool_choice".into(), Value::String(tool.clone()));
    } else if args.tool_choice_required {
        extra.insert("tool_choice_required".into(), Value::Bool(true));
    }
    if let Some(format) = args.response_format {
        extra.insert("response_format".into(), Value::Object(format));
    }
    if args.volatile_suffix_messages > 0 {
        extra.insert(
            VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY.into(),
            Value::from(args.volatile_suffix_messages),
        );
    }
    Ok(LLMRequest {
        model: args.model,
        messages: args.messages,
        tools: args.tools,
        max_tokens: args.max_tokens,
        temperature: args.temperature,
        extra,
        observability: args.observability,
    })
}

/// One pass of the request view.
///
/// `plan` sees the view the stage acts on (after the stages before it that
/// change which messages there are - none of the per-message stages do) and
/// decides; `rewrite` then gets each message, possibly already rewritten by
/// an earlier stage, and returns `None` to leave it as it is.
pub trait ViewStage {
    /// Decide over the whole view: `view[i]` as the earlier stages leave it
    /// is not known yet, so a stage whose decision depends on what an earlier
    /// stage writes reads only what that stage never changes (images, ids,
    /// roles). Return `false` when the stage has nothing to do.
    fn plan(&mut self, view: &[Arc<Message>]) -> bool;

    /// Whether this stage rewrites message `index`, with a digest of what it
    /// decides hashed into `state`; asked of the view's own message, before
    /// any stage ran, and without rendering or copying. Two runs that decide
    /// the same for the same message produce the same rewrite, which is what
    /// lets [`OutboundPipeline::run`] reuse the previous run's copy.
    fn decision(&mut self, index: usize, message: &Message, state: &mut DefaultHasher) -> bool;

    /// Message `index` of the view after this stage.
    fn rewrite(
        &mut self,
        index: usize,
        message: &Message,
        render: &mut Render<'_>,
    ) -> Result<Option<Message>, PortError>;
}

/// Eviction of unmarked read-shaped results (`evict_history_for_llm`), as a
/// stage: the plan is made over the engine's whole history.
#[non_exhaustive]
pub struct EvictionStage<'h> {
    plan: Option<EvictionPlan<'h>>,
    /// The evicted call ids, in view order.
    pub evicted: Vec<String>,
}

impl<'h> EvictionStage<'h> {
    /// The eviction stage of a history, under the engine's constants and the host's tool names.
    pub fn new(
        history: &'h HistorySnapshot,
        rc: &LoopConstants,
        pinned_ids: &HashSet<String>,
        roles: &ToolRoleMap,
    ) -> Self {
        Self {
            plan: EvictionPlan::new(history, rc, pinned_ids, roles),
            evicted: Vec::new(),
        }
    }
}

impl ViewStage for EvictionStage<'_> {
    fn plan(&mut self, _view: &[Arc<Message>]) -> bool {
        self.plan.is_some()
    }

    fn decision(&mut self, _index: usize, message: &Message, state: &mut DefaultHasher) -> bool {
        let Some(plan) = &self.plan else {
            return false;
        };
        if !plan.decision(message, state) {
            return false;
        }
        plan.evicted_ids(message, &mut self.evicted);
        true
    }

    fn rewrite(
        &mut self,
        _index: usize,
        message: &Message,
        render: &mut Render<'_>,
    ) -> Result<Option<Message>, PortError> {
        let mut scratch = Vec::new();
        match &self.plan {
            Some(plan) => plan.apply(message, render, &mut scratch),
            None => Ok(None),
        }
    }
}

/// Keeping the newest tool images (`retain_recent_tool_images`). The stages
/// before it change text and leave images where they are, so the plan made
/// over the view's images is the plan over what the request carries.
pub struct ImageRetentionStage<'r> {
    rc: &'r LoopConstants,
    plan: Option<ImageRetentionPlan>,
}

impl<'r> ImageRetentionStage<'r> {
    /// The image retention stage under `rc`.
    pub fn new(rc: &'r LoopConstants) -> Self {
        Self { rc, plan: None }
    }
}

impl ViewStage for ImageRetentionStage<'_> {
    fn plan(&mut self, view: &[Arc<Message>]) -> bool {
        if self.rc.tool_result_image_keep.is_none() {
            return false;
        }
        self.plan = ImageRetentionPlan::new(view.iter().map(|m| m.as_ref()), self.rc);
        self.plan.is_some()
    }

    fn decision(&mut self, index: usize, _message: &Message, state: &mut DefaultHasher) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|plan| plan.decision(index, state))
    }

    fn rewrite(
        &mut self,
        index: usize,
        message: &Message,
        render: &mut Render<'_>,
    ) -> Result<Option<Message>, PortError> {
        match &self.plan {
            Some(plan) => plan.apply(index, message, render),
            None => Ok(None),
        }
    }
}

/// The rewrites of the previous view, reused when a message and every
/// stage's decision about it are the same again. Held by whoever builds the
/// requests of one engine, next to its template provider: a rewrite is only
/// the same when the templates are. Each run keeps exactly the rewrites of
/// its own view, so the cache is never larger than one view's rewrites.
#[derive(Default)]
pub struct ViewCache {
    entries: HashMap<(usize, u64), (Weak<Message>, Arc<Message>)>,
}

impl ViewCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many messages it remembers.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it remembers none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Forget every rewrite (the templates changed).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// The outbound view, built in one walk over the messages.
#[derive(Default)]
pub struct OutboundPipeline<'s> {
    stages: Vec<&'s mut dyn ViewStage>,
}

/// What the last [`OutboundPipeline::run`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PipelineStats {
    /// How many messages the walk looked at.
    pub messages: usize,
    /// Messages of the view that are not the history's own.
    pub rewritten: usize,
    /// Stage rewrites performed (several on one message are one copy).
    pub rewrites: usize,
    /// Rewritten messages taken from the previous run.
    pub reused: usize,
}

impl<'s> OutboundPipeline<'s> {
    /// A pipeline with no stages.
    pub fn new() -> Self {
        Self { stages: Vec::new() }
    }

    /// Add a stage, in the reference's order of passes.
    pub fn stage(mut self, stage: &'s mut dyn ViewStage) -> Self {
        self.stages.push(stage);
        self
    }

    /// The view of `view`: every planned stage applied to every message.
    pub fn run(
        &mut self,
        view: Vec<Arc<Message>>,
        render: &mut Render<'_>,
        cache: &mut ViewCache,
    ) -> Result<(Vec<Arc<Message>>, PipelineStats), PortError> {
        let mut stats = PipelineStats {
            messages: view.len(),
            ..PipelineStats::default()
        };
        let active: Vec<usize> = (0..self.stages.len())
            .filter(|i| self.stages[*i].plan(&view))
            .collect();
        if active.is_empty() {
            cache.clear();
            return Ok((view, stats));
        }
        let previous = std::mem::take(&mut cache.entries);
        let mut out = Vec::with_capacity(view.len());
        for (index, shared) in view.into_iter().enumerate() {
            let mut state = DefaultHasher::new();
            let mut deciding = Vec::new();
            for stage in &active {
                state.write_usize(*stage);
                if self.stages[*stage].decision(index, &shared, &mut state) {
                    deciding.push(*stage);
                }
            }
            if deciding.is_empty() {
                out.push(shared);
                continue;
            }
            let key = (Arc::as_ptr(&shared) as usize, state.finish());
            if let Some((source, copy)) = previous.get(&key)
                && Weak::as_ptr(source) == Arc::as_ptr(&shared)
            {
                stats.rewritten += 1;
                stats.reused += 1;
                cache.entries.insert(key, (source.clone(), copy.clone()));
                out.push(copy.clone());
                continue;
            }
            let mut current: Cow<'_, Message> = Cow::Borrowed(shared.as_ref());
            for stage in deciding {
                if let Some(rewritten) = self.stages[stage].rewrite(index, &current, render)? {
                    current = Cow::Owned(rewritten);
                    stats.rewrites += 1;
                }
            }
            match current {
                Cow::Borrowed(_) => out.push(shared),
                Cow::Owned(message) => {
                    stats.rewritten += 1;
                    let copy = Arc::new(message);
                    cache
                        .entries
                        .insert(key, (Arc::downgrade(&shared), copy.clone()));
                    out.push(copy);
                }
            }
        }
        Ok((out, stats))
    }
}

/// The history view of the next request and the call ids eviction replaced
/// in it (`_llm_history(engine)`, `query.py:1159-1227`). Every pass rewrites
/// the view only - the engine's history keeps the whole values - and a
/// message no pass rewrites is the history's own `Arc`.
#[non_exhaustive]
pub struct LlmHistory {
    /// The messages of the next request.
    pub view: Vec<Arc<Message>>,
    /// The call ids whose results eviction replaced in them.
    pub evicted: Vec<String>,
}

/// `_llm_history(engine)` over `history` (the engine's, as the caller read
/// it): eviction, the compaction checkpoint, stale trimming, tool image
/// retention and the split, in the reference's order. The stale-trim
/// decision is sticky for the run: the engine state's
/// `trimmed_tool_result_ids` (`_trimmed_tool_result_ids`) is read and
/// replaced here.
pub fn llm_history(
    engine: &QueryEngine,
    cx: &CallCx,
    history: &HistorySnapshot,
) -> Result<LlmHistory, PortError> {
    let config = engine.config();
    let rc = &config.rc;
    // `engine.prompt_provider`: the config's, else the bundled one.
    let render =
        |name: &str, context: &Map<String, Value>| engine.prompt_text(cx, name, context.clone());
    let (pinned, checkpoint) = engine.with_state_host(|s| {
        (
            s.pinned_tool_result_ids.clone(),
            s.compact_checkpoint.clone(),
        )
    });
    // `:1163-1169`.
    let mut evict_render = render;
    let (evicted_view, evicted) =
        evicted_history(history, rc, &mut evict_render, &pinned, &config.tool_roles)?;
    // `:1170`: `apply_checkpoint(view, getattr(engine, "compact_checkpoint", None))`.
    let checkpoint = checkpoint.map(|shared| shared.get());
    let mut view = apply_checkpoint(&evicted_view, checkpoint.as_ref());
    // `:1171-1186`: after the checkpoint, before the split; the decision is
    // sticky and the engine keeps it.
    if rc.tool_result_stale_trim_enabled {
        let already = engine.with_state_host(|s| s.trimmed_tool_result_ids.clone());
        let (trimmed, sticky) =
            trim_stale_results(&view, rc, &render, &pinned, already, &config.tool_roles)?;
        view = trimmed;
        engine.with_state_host(|s| s.trimmed_tool_result_ids = sticky);
    }
    let mut view = shared_messages(&view);
    // `:1187-1193`: after the checkpoint and the trim.
    if rc.tool_result_image_keep.is_some() {
        let mut image_render = render;
        view = retain_recent_tool_images_in(view, rc, &mut image_render)?;
    }
    // `:1194-1226`: the projection replaces the text in the view only.
    if rc.tool_result_split_enabled {
        for message in &mut view {
            if let Some(projected) = split_message(message, rc) {
                *message = Arc::new(projected);
            }
        }
    }
    Ok(LlmHistory { view, evicted })
}

/// `message` with every result `project_result_content` shortens replaced
/// by its projection, or `None` when none is (`query.py:1199-1225`).
fn split_message(message: &Message, rc: &LoopConstants) -> Option<Message> {
    let mut projections: Vec<Option<String>> = Vec::new();
    let mut changed = false;
    for block in &message.content_blocks {
        let projected = match block {
            // `split_plan` first: a result that stays whole is not copied.
            ContentBlock::ToolResult(result)
                if split_plan(
                    i64::try_from(py_len(&result.content)).unwrap_or(i64::MAX),
                    rc,
                    result.canonical_ref.as_deref(),
                )
                .is_some() =>
            {
                let projection =
                    project_result_content(&result.content, rc, result.canonical_ref.as_deref());
                projection.is_shortened().then_some(projection.content)
            }
            _ => None,
        };
        changed |= projected.is_some();
        projections.push(projected);
    }
    if !changed {
        return None;
    }
    let blocks = message
        .content_blocks
        .iter()
        .zip(projections)
        .map(|(block, projected)| match (block, projected) {
            (ContentBlock::ToolResult(result), Some(content)) => {
                ContentBlock::ToolResult(ToolResultBlock {
                    content,
                    ..result.clone_without_content()
                })
            }
            (block, _) => block.clone(),
        })
        .collect();
    let mut copy = message.clone_without_blocks();
    copy.content_blocks = blocks;
    Some(copy)
}

/// `_repair_outbound_tool_pairing(messages, *, placeholder)`
/// (`query.py:13036-13176`): a pairing-valid, adjacency-correct copy of the
/// outbound list, run on every request. Each kept tool call of an assistant
/// message is followed at once, in call order, by a tool message with its
/// first real result found anywhere in the list, or by an `is_error` result
/// saying `placeholder`; every result block elsewhere is dropped (with a
/// message it leaves empty), and only the first occurrence of a call id is
/// kept (an assistant message left empty by that is dropped). Messages the
/// repair does not rebuild are the list's own `Arc`s; the tool messages it
/// emits are new, stamped now, as `Message(role=tool, content_blocks=[block])`.
pub fn repair_outbound_tool_pairing(
    messages: Vec<Arc<Message>>,
    placeholder: &str,
) -> Vec<Arc<Message>> {
    match repair_outbound_tool_pairing_with(messages, || {
        Ok::<_, std::convert::Infallible>(placeholder.to_owned())
    }) {
        Ok(repaired) => repaired,
        Err(never) => match never {},
    }
}

/// [`repair_outbound_tool_pairing`] with the placeholder asked for only when
/// a call has no result to pair with, at most once. For a placeholder that
/// is a pure function of nothing (the bundled template): most requests pair
/// every call, and they never render it.
pub fn repair_outbound_tool_pairing_with<E>(
    messages: Vec<Arc<Message>>,
    mut placeholder: impl FnMut() -> Result<String, E>,
) -> Result<Vec<Arc<Message>>, E> {
    use crate::contracts::types::MessageRole;
    let mut rendered: Option<String> = None;
    // Pass 1 (`:13077-13085`): the first real result per id.
    let mut result_block_by_id: HashMap<&str, &ToolResultBlock> = HashMap::new();
    for message in &messages {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(result) = block {
                result_block_by_id
                    .entry(result.tool_call_id.as_str())
                    .or_insert(result);
            }
        }
    }
    let mut out = Repaired::of(&messages);
    let mut seen_tool_use_ids: HashSet<&str> = HashSet::new();
    let mut emitted_result_ids: HashSet<&str> = HashSet::new();
    for shared in &messages {
        if shared.role == MessageRole::Assistant {
            // `:13094-13115`: the first occurrence of each call id.
            let mut kept_tool_use_ids: Vec<&str> = Vec::new();
            let mut changed = false;
            for block in &shared.content_blocks {
                if let ContentBlock::ToolUse(call) = block {
                    if !seen_tool_use_ids.insert(call.tool_call_id.as_str()) {
                        changed = true;
                        continue;
                    }
                    kept_tool_use_ids.push(call.tool_call_id.as_str());
                }
            }
            if changed {
                let mut seen_here: HashSet<&str> = HashSet::new();
                let blocks: Vec<ContentBlock> = shared
                    .content_blocks
                    .iter()
                    .filter(|block| match block {
                        ContentBlock::ToolUse(call) => {
                            kept_tool_use_ids.contains(&call.tool_call_id.as_str())
                                && seen_here.insert(call.tool_call_id.as_str())
                        }
                        _ => true,
                    })
                    .cloned()
                    .collect();
                if blocks.is_empty() {
                    continue;
                }
                let mut copy = shared.clone_without_blocks();
                copy.content_blocks = blocks;
                out.push(Arc::new(copy));
            } else {
                out.keep(shared);
            }
            // `:13116-13138`: each kept call's result right after it.
            for call_id in kept_tool_use_ids {
                if !emitted_result_ids.insert(call_id) {
                    continue;
                }
                let block = match result_block_by_id.get(call_id) {
                    Some(real) => (*real).clone(),
                    None => {
                        if rendered.is_none() {
                            rendered = Some(placeholder()?);
                        }
                        let text = rendered.as_deref().unwrap_or_default();
                        let mut synthetic = ToolResultBlock::new(call_id, text);
                        synthetic.is_error = true;
                        synthetic
                    }
                };
                out.push(Arc::new(Message::new(
                    MessageRole::Tool,
                    vec![ContentBlock::ToolResult(block)],
                )));
            }
            continue;
        }
        // `:13140-13157`: every result block of any other message goes.
        if !shared
            .content_blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolResult(_)))
        {
            out.keep(shared);
            continue;
        }
        let blocks: Vec<ContentBlock> = shared
            .content_blocks
            .iter()
            .filter(|block| !matches!(block, ContentBlock::ToolResult(_)))
            .cloned()
            .collect();
        if blocks.is_empty() {
            continue;
        }
        let mut copy = shared.clone_without_blocks();
        copy.content_blocks = blocks;
        out.push(Arc::new(copy));
    }
    // A list the repair left as it was - no call, no result - is the list
    // itself; one it only cut short at the end is that list, cut.
    let (kept, repaired) = out.done();
    match repaired {
        Some(repaired) => Ok(repaired),
        None => {
            let mut messages = messages;
            messages.truncate(kept);
            Ok(messages)
        }
    }
}

/// The list a repair writes, made only once it differs from the list it
/// reads: until then what was written is the first `kept` messages of the
/// source, and nothing is copied.
struct Repaired<'m> {
    source: &'m [Arc<Message>],
    kept: usize,
    out: Option<Vec<Arc<Message>>>,
}

impl<'m> Repaired<'m> {
    fn of(source: &'m [Arc<Message>]) -> Self {
        Self {
            source,
            kept: 0,
            out: None,
        }
    }

    /// Write a message of the source as it is.
    fn keep(&mut self, shared: &Arc<Message>) {
        if self.out.is_none()
            && self
                .source
                .get(self.kept)
                .is_some_and(|next| Arc::ptr_eq(next, shared))
        {
            self.kept += 1;
            return;
        }
        self.written().push(Arc::clone(shared));
    }

    /// Write a message the repair made.
    fn push(&mut self, made: Arc<Message>) {
        self.written().push(made);
    }

    fn written(&mut self) -> &mut Vec<Arc<Message>> {
        let (source, kept) = (self.source, self.kept);
        self.out.get_or_insert_with(|| {
            let mut out = Vec::with_capacity(source.len());
            out.extend_from_slice(&source[..kept]);
            out
        })
    }

    /// How many leading messages of the source were written and nothing
    /// else, or the list written.
    fn done(self) -> (usize, Option<Vec<Arc<Message>>>) {
        (self.kept, self.out)
    }
}

/// The history as a list of its shared messages: one pointer copy each.
pub fn shared_messages(history: &HistorySnapshot) -> Vec<Arc<Message>> {
    let mut out = Vec::with_capacity(history.len());
    out.extend(history.iter_shared().cloned());
    out
}
