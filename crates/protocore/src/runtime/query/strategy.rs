// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The loop strategy's step of a turn (`query.py:2667-2682`): the engine as
//! the Deep strategy sees it ([`StrategyEngine`]), and the step itself.
//!
//! The plan call is built on the same wire path the action stream uses: the
//! system sections before the context's messages, the request through
//! `build_llm_request` with the run's observability context, the stream
//! under the shared idle watchdog ([`super::stream::IdleWatchdog`]), its
//! usage folded into the run's totals and the tree's ledger. What the action
//! stream does not build yet, the plan call refuses as well: the outbound
//! tool-pairing repair over a history with tool calls, a non-leading system
//! message, a manifest sink.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::stream::{IdleWatchdog, WatchedDelta, first_delta_budget, next_watched_delta};
use super::{QueryEngine, TurnError, yield_event};
use crate::contracts::llm::{LLMObservabilityContext, LLMRequest, ProviderDelta};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{ContentBlock, Message, MessageRole, TextBlock};
use crate::exec::emitter::Closed;
use crate::ports::PortError;
use crate::ports::drive::{CallCx, PortStream};
use crate::ports::llm::{ProviderStream, StreamItem, StreamKind};
use crate::runtime::context::manager::{ContextBundle, detect_active_language};
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::loop_strategies::{
    AgentLoop, DeepStrategy, PlanRequestSpec, PlanUsage, StrategyEngine,
};
use crate::runtime::turn_policies::{EventSink, PolicyStop};

/// `engine._deep_plan_reasoning`: the CoT of the plan stream, kept between
/// the plan call and the planning turn it is recorded with.
#[derive(Default)]
struct DeepPlanReasoning(Option<String>);

/// The engine as the Deep strategy sees it, for one drive.
struct PlanHost<'e> {
    engine: &'e QueryEngine,
    /// A witness of the drive, for the reads that need one outside a
    /// call the strategy makes with its own.
    cx: CallCx,
}

fn unbuilt(area: &str, what: &str) -> PortError {
    crate::runtime::query_engine::unbuilt_port_error(area, what)
}

/// `_prepend_system_sections(sections, messages)` (`query.py:12997`): one
/// system message of the non-empty sections joined by a blank line, before
/// the messages; none when no section has text.
fn prepend_system_sections(sections: &[String], messages: &[Arc<Message>]) -> Vec<Message> {
    let body: Vec<&str> = sections
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Vec::with_capacity(messages.len() + 1);
    if !body.is_empty() {
        out.push(Message::new(
            MessageRole::System,
            vec![ContentBlock::Text(TextBlock::new(body.join("\n\n")))],
        ));
    }
    out.extend(messages.iter().map(|m| (**m).clone()));
    out
}

impl StrategyEngine for PlanHost<'_> {
    fn rc(&self) -> Arc<LoopConstants> {
        self.engine.rc()
    }

    fn run_id(&self) -> String {
        self.engine.config().run_id.clone()
    }

    fn tenant_id(&self) -> String {
        self.engine.config().tenant_id.clone()
    }

    fn turn_id(&self) -> Result<String, PortError> {
        Ok(self.engine.turn_id())
    }

    fn new_tool_call_id(&self) -> String {
        QueryEngine::new_tool_call_id()
    }

    fn append_history(&self, message: Message) -> Result<(), PortError> {
        self.engine
            .with_state_host(|s| s.history.push(Arc::new(message)));
        Ok(())
    }

    fn plan_messages(
        &self,
        _cx: &CallCx,
        context: &ContextBundle,
    ) -> Result<Vec<Message>, PortError> {
        let messages = prepend_system_sections(&context.system_prompt_sections, &context.messages);
        // `_repair_outbound_tool_pairing`: a history with no tool call has
        // nothing to pair.
        if messages.iter().any(|m| {
            m.content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse(_) | ContentBlock::ToolResult(_)))
        }) {
            return Err(unbuilt(
                "context",
                "_repair_outbound_tool_pairing over a plan call's history with tool calls",
            ));
        }
        // `_normalize_outbound_system_messages` (`loop_strategies.py:327-338`).
        let messages = super::stream::normalize_outbound_system_messages_warned(
            self.engine,
            messages.into_iter().map(Arc::new).collect(),
            "plan-call boundary (vLLM-400 guard)",
        );
        let messages: Vec<Message> = messages
            .into_iter()
            .map(|m| Arc::try_unwrap(m).unwrap_or_else(|m| (*m).clone()))
            .collect();
        Ok(messages)
    }

    fn build_plan_request(&self, spec: PlanRequestSpec) -> Result<LLMRequest, PortError> {
        let config = self.engine.config();
        let (thinking_enabled, reasoning_effort) = if spec.thinking_with_effort {
            (Some(true), Some(self.engine.effective_reasoning_effort()))
        } else {
            (None, None)
        };
        super::request::build_llm_request(super::request::RequestArgs {
            model: self.engine.effective_model_name(),
            messages: spec.messages.into_iter().map(Arc::new).collect(),
            max_tokens: spec.max_tokens,
            tools: spec.tools,
            temperature: None,
            thinking_enabled,
            reasoning_effort,
            forced_tool_choice: spec.forced_tool_choice,
            tool_choice_required: false,
            response_format: spec.response_format,
            cache_breakpoints: None,
            volatile_suffix_messages: 0,
            // `_observability_context(engine, call_purpose=...,
            // call_category=...)` (`query.py:1675`).
            observability: Some(LLMObservabilityContext {
                tenant_id: Some(config.tenant_id.clone()),
                run_id: Some(config.run_id.clone()),
                parent_run_id: config.parent_run_id.clone(),
                session_id: Some(config.session_id.clone()),
                principal_id: None,
                agent_id: config.subagent_id.clone(),
                call_purpose: Some(spec.call_purpose.into()),
                call_category: Some(spec.call_category.into()),
                cache_key: config.cache_key.clone(),
            }),
        })
        .map_err(|e| {
            PortError::exception(["builtins.ValueError", "builtins.Exception"], e.to_string())
        })
    }

    fn manifest_request<'a>(
        &'a self,
        _cx: &'a CallCx,
        _request: &'a LLMRequest,
        _call_purpose: &'static str,
    ) -> BoxFuture<'a, Result<(), PortError>> {
        // Inert with no sink configured (`query.py:1847`).
        let sink = self.engine.config().request_manifest_sink.is_some();
        Box::pin(async move {
            if sink {
                return Err(unbuilt("stream", "_manifest_request with a manifest sink"));
            }
            Ok(())
        })
    }

    fn open_plan_stream<'a>(
        &'a self,
        cx: &'a CallCx,
        request: LLMRequest,
    ) -> BoxFuture<'a, Result<Box<dyn PortStream<ProviderDelta> + 'a>, PortError>> {
        Box::pin(async move {
            let rc = self.engine.rc();
            let watchdog = IdleWatchdog::new(&rc, first_delta_budget(&request, &rc));
            let llm = cx.ports().llm.clone();
            let stream =
                crate::runtime::turn_policies::await_port(cx, llm.stream_with_tools(cx, request))
                    .await?;
            Ok(Box::new(WatchedPlanStream {
                watchdog,
                stream,
                kind: None,
                timer: self.engine.timer(),
            }) as Box<dyn PortStream<ProviderDelta> + 'a>)
        })
    }

    fn charge_plan_usage(&self, usage: PlanUsage) -> Result<(), PortError> {
        let engine = self.engine;
        let rc = engine.rc();
        let allowances = crate::runtime::run_work_budget::RcAllowances::new(
            Some(rc.max_subagent_runs_per_tree),
            Some(rc.max_total_tokens_per_tree),
        );
        engine.with_state_host(|s| {
            s.total_usage.add(
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_creation_tokens,
            );
        });
        let ledger = engine
            .run_state()
            .with(|d| d.ensure_run_work_ledger(&allowances).clone());
        ledger.charge_tokens(usage.input_tokens, usage.output_tokens);
        let config = engine.config();
        if let Some(observer) = config.cache_observer.as_ref() {
            observer.record_run_cache_hit_rate(
                &self.cx,
                &config.tenant_id,
                usage.cache_read_tokens,
                usage.input_tokens,
                0,
            )?;
        }
        Ok(())
    }

    fn stash_plan_reasoning(&self, reasoning: String) {
        self.engine
            .slots()
            .with_unwitnessed(|slot: &mut DeepPlanReasoning| slot.0 = Some(reasoning));
    }

    fn take_plan_reasoning(&self) -> Option<String> {
        self.engine
            .slots()
            .with_unwitnessed(|slot: &mut DeepPlanReasoning| slot.0.take())
    }
}

/// `_iter_with_idle_watchdog(_normalised_deltas(stream), ...)`: the plan
/// stream as provider deltas, each wait bounded by the shared watchdog; a
/// wait that runs out raises the watchdog's idle error, as the provider's
/// own failure would.
struct WatchedPlanStream {
    watchdog: IdleWatchdog,
    stream: ProviderStream,
    kind: Option<StreamKind>,
    timer: Arc<Box<dyn crate::exec::clock::Timer>>,
}

impl PortStream<ProviderDelta> for WatchedPlanStream {
    fn next<'a>(&'a mut self, cx: &CallCx) -> crate::ports::PortFuture<'a, Option<ProviderDelta>> {
        let cx = cx.fork();
        crate::ports::native(async move {
            loop {
                let next = next_watched_delta(
                    &mut self.watchdog,
                    &mut self.stream,
                    &mut self.kind,
                    &cx,
                    &**self.timer,
                )
                .await
                .map_err(PortError::from)?;
                match next {
                    WatchedDelta::End => return Ok(None),
                    WatchedDelta::Idle(error) | WatchedDelta::Failed(error) => return Err(error),
                    WatchedDelta::Delta(StreamItem::Delta(delta)) => return Ok(Some(delta)),
                    WatchedDelta::Delta(StreamItem::Event(event)) => {
                        match crate::runtime::llm::delta_bridge::provider_delta_of(&event) {
                            Ok(Some(delta)) => return Ok(Some(delta)),
                            Ok(None) => {}
                            Err(error) => {
                                return Err(PortError::exception(
                                    [
                                        "pydantic_core.ValidationError",
                                        "builtins.ValueError",
                                        "builtins.Exception",
                                    ],
                                    error.to_string(),
                                ));
                            }
                        }
                    }
                }
            }
        })
    }

    fn aclose<'a>(&'a mut self, cx: &CallCx) -> crate::ports::PortFuture<'a, ()> {
        self.stream.aclose(cx)
    }
}

/// Where the strategy's events go: the drive, like every event of the turn.
struct StepSink<'a> {
    engine: &'a QueryEngine,
    cx: &'a CallCx,
    failed: Option<TurnError>,
}

impl EventSink for StepSink<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        Box::pin(async move {
            match yield_event(self.engine, self.cx, event).await {
                Ok(()) => Ok(()),
                Err(TurnError::Closed) => Err(Closed),
                Err(other) => {
                    self.failed = Some(other);
                    Err(Closed)
                }
            }
        })
    }
}

/// `strategy.prepare_turn(engine, context)` for `run_mode="deep"`
/// (`query.py:2668-2671`) over the round's context. Whether the step
/// recorded a planning turn (the history grew), so the caller rebuilds the
/// context.
pub async fn prepare_deep_turn(
    engine: &QueryEngine,
    cx: &CallCx,
    history: &[Arc<Message>],
    tools: &[crate::contracts::types::ToolDefinition],
) -> Result<bool, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let latest = engine.latest_user_message();
    let bundle = ContextBundle {
        system_prompt_sections: config.system_prompt_sections.clone(),
        tools: tools.to_vec(),
        messages: history.to_vec(),
        active_language: detect_active_language(latest.as_deref()).to_owned(),
        budgets: crate::runtime::context::budgets::derive_budgets(&rc),
    };
    let host = PlanHost {
        engine,
        cx: cx.fork(),
    };
    let before = engine.history().len();
    let mut sink = StepSink {
        engine,
        cx,
        failed: None,
    };
    let result = DeepStrategy
        .prepare_turn(cx, &host, &bundle, &mut sink)
        .await;
    if let Some(failed) = sink.failed.take() {
        return Err(failed);
    }
    match result {
        Ok(()) => {}
        Err(PolicyStop::Closed) => return Err(TurnError::Closed),
        Err(PolicyStop::Port(error)) => return Err(error.into()),
    }
    Ok(engine.history().len() != before)
}

/// `DeepStrategy().prepare_turn(engine, context)` called by the host over a
/// context it built (`runtime/loop_strategies.py`): the plan step on this
/// engine, its events to `out` as the strategy yields them.
pub async fn deep_prepare_turn(
    engine: &QueryEngine,
    cx: &CallCx,
    context: &ContextBundle,
    out: &mut dyn EventSink,
) -> crate::runtime::turn_policies::PolicyResult {
    let host = PlanHost {
        engine,
        cx: cx.fork(),
    };
    DeepStrategy.prepare_turn(cx, &host, context, out).await
}

/// `await DeepStrategy()._fetch_plan_fallback(engine, full_messages,
/// surface_names, include_summary, max_tokens=...)` called by the host: the
/// JSON fallback of the plan call on this engine.
pub async fn deep_fetch_plan_fallback(
    engine: &QueryEngine,
    cx: &CallCx,
    full_messages: Vec<Message>,
    surface_names: &[String],
    include_summary: bool,
    max_tokens: i64,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>, PortError> {
    let host = PlanHost {
        engine,
        cx: cx.fork(),
    };
    DeepStrategy
        .fetch_plan_fallback(
            cx,
            &host,
            full_messages,
            surface_names,
            include_summary,
            max_tokens,
        )
        .await
}
