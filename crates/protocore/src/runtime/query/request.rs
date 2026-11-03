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
use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::llm::{CacheBreakpoint, LLMObservabilityContext};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::turn_context::VOLATILE_SUFFIX_MESSAGES_EXTRA_KEY;
use crate::contracts::types::{Message, ToolDefinition};
use crate::ports::PortError;
use crate::ports::history::HistorySnapshot;
use crate::runtime::request_budget::OutboundRequest;
use crate::runtime::result_eviction::{EvictionPlan, Render};
use crate::runtime::tool_image_retention::ImageRetentionPlan;

/// The arguments of [`build_llm_request`] (`build_llm_request(*, ...)`).
#[derive(Clone, Debug, Default)]
pub struct RequestArgs {
    pub model: String,
    pub messages: Vec<Arc<Message>>,
    pub max_tokens: i64,
    pub tools: Arc<Vec<ToolDefinition>>,
    pub temperature: Option<f64>,
    pub thinking_enabled: Option<bool>,
    pub reasoning_effort: Option<String>,
    pub forced_tool_choice: Option<String>,
    pub tool_choice_required: bool,
    pub response_format: Option<Map<String, Value>>,
    pub cache_breakpoints: Option<Vec<CacheBreakpoint>>,
    pub volatile_suffix_messages: i64,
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
pub fn build_llm_request(args: RequestArgs) -> Result<OutboundRequest, UnpairedThinking> {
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
    Ok(OutboundRequest {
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
pub struct EvictionStage<'h> {
    plan: Option<EvictionPlan<'h>>,
    /// The evicted call ids, in view order.
    pub evicted: Vec<String>,
}

impl<'h> EvictionStage<'h> {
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

    fn rewrite(
        &mut self,
        _index: usize,
        message: &Message,
        render: &mut Render<'_>,
    ) -> Result<Option<Message>, PortError> {
        match &self.plan {
            Some(plan) => plan.apply(message, render, &mut self.evicted),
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

/// The outbound view, built in one walk over the messages.
#[derive(Default)]
pub struct OutboundPipeline<'s> {
    stages: Vec<&'s mut dyn ViewStage>,
}

/// How many messages the last [`OutboundPipeline::run`] copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineStats {
    pub messages: usize,
    pub rewritten: usize,
    pub rewrites: usize,
}

impl<'s> OutboundPipeline<'s> {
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
    ) -> Result<(Vec<Arc<Message>>, PipelineStats), PortError> {
        let mut stats = PipelineStats {
            messages: view.len(),
            ..PipelineStats::default()
        };
        let active: Vec<usize> = (0..self.stages.len())
            .filter(|i| self.stages[*i].plan(&view))
            .collect();
        if active.is_empty() {
            return Ok((view, stats));
        }
        let mut out = Vec::with_capacity(view.len());
        for (index, shared) in view.into_iter().enumerate() {
            let mut current: Cow<'_, Message> = Cow::Borrowed(shared.as_ref());
            for stage in &active {
                if let Some(rewritten) = self.stages[*stage].rewrite(index, &current, render)? {
                    current = Cow::Owned(rewritten);
                    stats.rewrites += 1;
                }
            }
            match current {
                Cow::Borrowed(_) => out.push(shared),
                Cow::Owned(message) => {
                    stats.rewritten += 1;
                    out.push(Arc::new(message));
                }
            }
        }
        Ok((out, stats))
    }
}

/// The history as a list of its shared messages: one pointer copy each.
pub fn shared_messages(history: &HistorySnapshot) -> Vec<Arc<Message>> {
    let mut out = Vec::with_capacity(history.len());
    out.extend((0..history.len()).filter_map(|i| history.get_shared(i).cloned()));
    out
}
