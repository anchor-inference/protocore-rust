// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `runtime/loop_strategies.py` at the pin: the Direct and Deep strategies on
//! a scripted engine. Every branch of the plan call, of the prompted-JSON
//! fallback ladder and of the recording is asked here; the pure helpers are
//! in the golden cases (`tests/golden_policies.rs`).

#[path = "policies/fake_state.rs"]
pub mod fake_state;
#[path = "policies/log_capture.rs"]
pub mod log_capture;
#[path = "policies/rig.rs"]
pub mod rig;
#[path = "policies/support.rs"]
pub mod support;

use std::collections::VecDeque;
use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{
    LLMRequest, LlmError, LlmErrorKind, ProviderDelta, ProviderDeltaKind, ProviderFailure,
    ProviderFailureReason,
};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, ToolDefinition, ToolParameterSchema,
};
use protocore::ports::drive::PortStream;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::context::budgets::derive_budgets;
use protocore::runtime::context::manager::ContextBundle;
use protocore::runtime::events::types::EventType;
use protocore::runtime::loop_strategies::{
    AgentLoop, DeepStrategy, DirectStrategy, PlanRequestSpec, PlanUsage, StrategyEngine,
    is_fallback_worthy, select_strategy,
};
use protocore::runtime::turn_policies::{PolicyStop, VecSink, llm_port_error};
use rig::*;
use serde_json::{Value, json};

/// One scripted stream: deltas then an optional error, or a refusal to open.
#[derive(Clone)]
enum Script {
    Deltas(Vec<ProviderDelta>),
    /// Deltas, then this error out of the stream.
    Fails(Vec<ProviderDelta>, PortError),
    /// The call itself raises.
    Refuses(PortError),
}

struct Scripted {
    items: VecDeque<ProviderDelta>,
    error: Option<PortError>,
}

impl PortStream<ProviderDelta> for Scripted {
    fn next<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, Option<ProviderDelta>> {
        if let Some(item) = self.items.pop_front() {
            return ready(Ok(Some(item)));
        }
        match self.error.take() {
            Some(error) => ready(Err(error)),
            None => ready(Ok(None)),
        }
    }

    fn aclose<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, ()> {
        ready(Ok(()))
    }
}

struct Engine {
    rc: Arc<LoopConstants>,
    log: Log,
    scripts: Arc<support::Shared<VecDeque<Script>>>,
    surface: Vec<String>,
    specs: Arc<support::Shared<Vec<PlanRequestSpec>>>,
    history: Arc<support::Shared<Vec<Message>>>,
    stash: Arc<support::Shared<Option<String>>>,
    usage: Arc<support::Shared<Vec<PlanUsage>>>,
    /// The request the builder hands back (so a test can make it overflow).
    request: LLMRequest,
}

fn engine(rc: LoopConstants, surface: &[&str], scripts: Vec<Script>) -> Engine {
    Engine {
        rc: Arc::new(rc),
        log: Arc::default(),
        scripts: support::Shared::new(scripts.into()),
        surface: surface.iter().map(|s| (*s).to_owned()).collect(),
        specs: support::Shared::new(Vec::new()),
        history: support::Shared::new(Vec::new()),
        stash: support::Shared::new(None),
        usage: support::Shared::new(Vec::new()),
        request: LLMRequest::new("m", Vec::new()),
    }
}

impl Engine {
    /// The bundle the loop hands the strategy: the surface as tools, the
    /// budgets of the engine's constants.
    fn bundle(&self) -> ContextBundle {
        ContextBundle {
            system_prompt_sections: Vec::new(),
            tools: self
                .surface
                .iter()
                .map(|name| ToolDefinition::new(name.as_str(), "", ToolParameterSchema::default()))
                .collect(),
            messages: Vec::new(),
            active_language: "en".to_owned(),
            budgets: derive_budgets(&self.rc),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.log.with(|l| l.clone())
    }
}

impl StrategyEngine for Engine {
    fn rc(&self) -> Arc<LoopConstants> {
        self.rc.clone()
    }
    fn run_id(&self) -> String {
        "run-1".to_owned()
    }
    fn tenant_id(&self) -> String {
        "tenant-1".to_owned()
    }
    fn turn_id(&self) -> Result<String, PortError> {
        Ok("turn-9".to_owned())
    }
    fn new_tool_call_id(&self) -> String {
        "plan-call".to_owned()
    }
    fn append_history(&self, message: Message) -> Result<(), PortError> {
        self.history.with(|h| h.push(message));
        Ok(())
    }
    fn plan_messages(&self, _: &CallCx, _: &ContextBundle) -> Result<Vec<Message>, PortError> {
        note(&self.log, "plan_messages");
        Ok(vec![fake_state::user("the task")])
    }
    fn build_plan_request(&self, spec: PlanRequestSpec) -> Result<LLMRequest, PortError> {
        note(&self.log, format!("build:{}", spec.call_purpose));
        self.specs.with(|s| s.push(spec));
        Ok(self.request.clone())
    }
    fn manifest_request<'a>(
        &'a self,
        _: &'a CallCx,
        _: &'a LLMRequest,
        purpose: &'static str,
    ) -> BoxFuture<'a, Result<(), PortError>> {
        note(&self.log, format!("manifest:{purpose}"));
        Box::pin(std::future::ready(Ok(())))
    }
    fn open_plan_stream<'a>(
        &'a self,
        _: &'a CallCx,
        _: LLMRequest,
    ) -> BoxFuture<'a, Result<Box<dyn PortStream<ProviderDelta> + 'a>, PortError>> {
        note(&self.log, "open");
        let script = self
            .scripts
            .with(|s| s.pop_front())
            .expect("a scripted stream");
        Box::pin(std::future::ready(match script {
            Script::Refuses(error) => Err(error),
            Script::Deltas(items) => Ok(Box::new(Scripted {
                items: items.into(),
                error: None,
            }) as Box<dyn PortStream<ProviderDelta>>),
            Script::Fails(items, error) => Ok(Box::new(Scripted {
                items: items.into(),
                error: Some(error),
            }) as Box<dyn PortStream<ProviderDelta>>),
        }))
    }
    fn charge_plan_usage(&self, usage: PlanUsage) -> Result<(), PortError> {
        self.usage.with(|u| u.push(usage));
        Ok(())
    }
    fn stash_plan_reasoning(&self, reasoning: String) {
        self.stash.with(|s| *s = Some(reasoning));
    }
    fn take_plan_reasoning(&self) -> Option<String> {
        self.stash.with(Option::take)
    }
}

// ---- scripting helpers ---------------------------------------------------

fn plan_delta(plan: Value) -> ProviderDelta {
    let mut delta = ProviderDelta::new(ProviderDeltaKind::ToolUseStop);
    delta.tool_name = Some("Plan".to_owned());
    delta.tool_call_id = Some("p1".to_owned());
    delta.tool_input_final = plan.as_object().cloned();
    delta
}

fn good_plan() -> Value {
    json!({"plan": ["read it", "answer"], "next_tool": "Read", "task_complete": false})
}

fn thinking(text: &str) -> ProviderDelta {
    let mut delta = ProviderDelta::new(ProviderDeltaKind::Thinking);
    delta.content = Some(text.to_owned());
    delta
}

fn text(text: &str) -> ProviderDelta {
    let mut delta = ProviderDelta::new(ProviderDeltaKind::Text);
    delta.content = Some(text.to_owned());
    delta
}

fn usage(fields: Value) -> ProviderDelta {
    let mut delta = ProviderDelta::new(ProviderDeltaKind::Usage);
    delta.usage = fields.as_object().cloned();
    delta
}

fn rejected(reason: ProviderFailureReason, fallback: bool) -> PortError {
    let mut verdict = ProviderFailure::new(reason, false, "strict schema refused");
    verdict.should_fallback = fallback;
    llm_port_error(LlmError::new(
        LlmErrorKind::Provider,
        "HTTP 400",
        Some(false),
        Some(verdict),
    ))
}

fn run(
    strategy: &dyn AgentLoop,
    engine: &Engine,
) -> (
    Result<(), PolicyStop>,
    Vec<protocore::ports::contract::TurnEvent>,
    Vec<log_capture::Record3>,
) {
    let rig = Rig::new();
    let mut sink = VecSink::default();
    let (result, records) = log_capture::capture(|| {
        block_on(strategy.prepare_turn(&rig.cx, engine, &engine.bundle(), &mut sink))
    });
    (result, sink.events, records)
}

fn warnings(records: &[log_capture::Record3]) -> Vec<String> {
    records
        .iter()
        .filter(|r| r.level == "WARN" && r.target == "protocore.runtime.loop_strategies")
        .map(|r| r.message.clone())
        .collect()
}

/// The warnings of a degraded step: the reason the plan call gave, then the
/// caller's own `plan_unparsed` for the missing plan.
fn degraded(records: &[log_capture::Record3]) -> Vec<String> {
    let mut all = warnings(records);
    assert_eq!(
        all.pop().as_deref(),
        Some("DIAG deep_strategy.plan_unparsed run=run-1 tenant=tenant-1")
    );
    all
}

fn plan_text(plan: Value) -> ProviderDelta {
    text(&plan.to_string())
}

// ---- direct ----------------------------------------------------------------

#[test]
fn direct_mode_has_no_pre_action_step() {
    let e = engine(LoopConstants::default(), &["Read"], vec![]);
    let (result, events, records) = run(&DirectStrategy, &e);
    assert!(result.is_ok());
    assert!(events.is_empty() && e.log.with(|l| l.is_empty()) && e.history.with(|h| h.is_empty()));
    assert!(records.is_empty());
}

#[test]
fn the_strategy_is_chosen_by_the_run_mode_and_direct_is_the_fallback() {
    for (mode, deep) in [
        ("deep", true),
        ("direct", false),
        ("", false),
        ("whatever", false),
    ] {
        let e = engine(
            LoopConstants::default(),
            &["Read"],
            vec![Script::Deltas(vec![plan_delta(good_plan())])],
        );
        let strategy = select_strategy(mode);
        let (result, events, _) = run(&*strategy, &e);
        assert!(result.is_ok());
        assert_eq!(!events.is_empty(), deep, "{mode:?}");
    }
}

// ---- deep: the forced plan call --------------------------------------------

#[test]
fn deep_mode_with_an_empty_surface_skips_the_step_and_says_so() {
    let e = engine(LoopConstants::default(), &[], vec![]);
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert_eq!(
        warnings(&records),
        ["DIAG deep_strategy.plan_skipped_empty_surface run=run-1 tenant=tenant-1"]
    );
    assert!(e.specs.with(|s| s.is_empty()));
}

#[test]
fn a_plan_is_one_reasoning_step_and_a_paired_recorded_turn() {
    let e = engine(
        LoopConstants::default(),
        &["Read", "Write"],
        vec![Script::Deltas(vec![
            thinking("let me think"),
            usage(json!({"input_tokens": 10, "output_tokens": 4, "cache_read_input_tokens": 3})),
            plan_delta(good_plan()),
        ])],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok());
    assert!(warnings(&records).is_empty());
    // exactly one event
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventType::ReasoningStep);
    assert_eq!(
        Value::Object(events[0].payload.clone()),
        json!({"turn_id": "turn-9", "plan": ["read it", "answer"], "next_tool": "Read",
               "task_complete": false})
    );
    // the request: forced call, native CoT bounded by effort, planning category
    let specs = e.specs.with(|s| s.clone());
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!(spec.forced_tool_choice.as_deref(), Some("Plan"));
    assert!(spec.thinking_with_effort && spec.response_format.is_none());
    assert_eq!(
        (spec.call_purpose, spec.call_category),
        ("deep_plan", "planning")
    );
    assert_eq!(spec.tools.len(), 1);
    assert_eq!(spec.tools[0].name, "Plan");
    assert_eq!(spec.messages.len(), 1);
    let rc = LoopConstants::default();
    assert_eq!(
        spec.max_tokens,
        ((rc.model_context_window as f64 * rc.llm_output_max_tokens_ratio).trunc() as i64).max(1)
    );
    assert_eq!(
        e.calls(),
        [
            "plan_messages",
            "build:deep_plan",
            "manifest:deep_plan",
            "open"
        ]
    );
    // the plan call's usage is accounted
    assert_eq!(
        e.usage.with(|u| u.clone()),
        [PlanUsage {
            input_tokens: 10,
            output_tokens: 4,
            cache_read_tokens: 3,
            cache_creation_tokens: 0
        }]
    );
    // history: the assistant turn carries the CoT and a Plan tool_use; then the result
    let history = e.history.with(|h| h.clone());
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].role, MessageRole::Assistant);
    assert_eq!(
        history[0].reasoning_content.as_deref(),
        Some("let me think")
    );
    match &history[0].content_blocks[0] {
        ContentBlock::ToolUse(call) => {
            assert_eq!(
                (call.tool_call_id.as_str(), call.name.as_str()),
                ("plan-call", "Plan")
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(history[1].role, MessageRole::Tool);
    match &history[1].content_blocks[0] {
        ContentBlock::ToolResult(result) => {
            assert_eq!(result.tool_call_id, "plan-call");
            assert!(!result.is_error);
        }
        other => panic!("{other:?}"),
    }
    // the stash was consumed by the record
    assert_eq!(e.stash.with(|s| s.clone()), None);
}

#[test]
fn the_summary_variant_asks_for_and_reports_a_reasoning_summary() {
    let rc = LoopConstants {
        agent_deep_plan_include_summary: true,
        ..LoopConstants::default()
    };
    let mut plan = good_plan();
    plan["reasoning_summary"] = json!("because");
    let e = engine(rc, &["Read"], vec![Script::Deltas(vec![plan_delta(plan)])]);
    let (_, events, _) = run(&DeepStrategy, &e);
    assert_eq!(events[0].payload["reasoning_summary"], json!("because"));
    let spec = e.specs.with(|s| s[0].clone());
    assert!(
        spec.tools[0]
            .parameters
            .required
            .iter()
            .any(|name| name == "reasoning_summary")
    );
    // no CoT was produced: the summary is the recorded turn's reasoning
    assert_eq!(
        e.history
            .with(|h| h[0].reasoning_content.clone())
            .as_deref(),
        Some("because")
    );
}

#[test]
fn a_summary_that_is_required_but_missing_degrades_to_the_shared_loop() {
    let rc = LoopConstants {
        agent_deep_plan_include_summary: true,
        ..LoopConstants::default()
    };
    let e = engine(
        rc,
        &["Read"],
        vec![Script::Deltas(vec![plan_delta(good_plan())])],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert_eq!(
        warnings(&records),
        ["DIAG deep_strategy.plan_unparsed run=run-1 tenant=tenant-1"]
    );
    assert!(e.history.with(|h| h.is_empty()));
    assert_eq!(e.stash.with(|s| s.clone()), None);
}

#[test]
fn a_stream_without_final_arguments_degrades_to_the_shared_loop() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![thinking("hm")])],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert_eq!(warnings(&records).len(), 1);
    // The CoT is stashed only when a valid plan will be recorded.
    assert_eq!(e.stash.with(|s| s.clone()), None);
    assert!(e.history.with(|h| h.is_empty()));
}

#[test]
fn a_plan_naming_a_tool_off_the_surface_is_not_a_plan() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![plan_delta(
            json!({"plan": ["x"], "next_tool": "Nope", "task_complete": false}),
        )])],
    );
    let (_, events, records) = run(&DeepStrategy, &e);
    assert!(events.is_empty());
    assert_eq!(warnings(&records).len(), 1);
}

#[test]
fn only_the_plan_tools_arguments_are_taken() {
    let mut other = plan_delta(good_plan());
    other.tool_name = Some("Bash".to_owned());
    other.tool_call_id = Some("b1".to_owned());
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![other])],
    );
    let (_, events, records) = run(&DeepStrategy, &e);
    assert!(events.is_empty());
    assert_eq!(warnings(&records).len(), 1);
}

#[test]
fn the_final_arguments_may_arrive_on_a_delta_that_only_carries_the_call_id() {
    let mut start = ProviderDelta::new(ProviderDeltaKind::ToolUseInput);
    start.tool_name = Some("Plan".to_owned());
    start.tool_call_id = Some("p1".to_owned());
    let mut last = ProviderDelta::new(ProviderDeltaKind::ToolUseStop);
    last.tool_call_id = Some("p1".to_owned());
    last.tool_input_final = good_plan().as_object().cloned();
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![start, last])],
    );
    let (_, events, _) = run(&DeepStrategy, &e);
    assert_eq!(events.len(), 1);
}

#[test]
fn an_empty_usage_envelope_is_not_accounted() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![
            usage(json!({})),
            plan_delta(good_plan()),
        ])],
    );
    let _ = run(&DeepStrategy, &e);
    assert!(e.usage.with(|u| u.is_empty()));
}

#[test]
fn an_unreadable_usage_count_is_the_errors_of_int() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![usage(json!({"input_tokens": "lots"}))])],
    );
    let (result, events, _) = run(&DeepStrategy, &e);
    match result {
        Err(PolicyStop::Port(error)) => assert!(error.is_instance("builtins.ValueError")),
        other => panic!("{other:?}"),
    }
    assert!(events.is_empty());
}

#[test]
fn an_error_that_is_not_a_provider_error_propagates() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Fails(
            vec![],
            port_error("builtins.KeyError", "oops"),
        )],
    );
    let (result, _, _) = run(&DeepStrategy, &e);
    match result {
        Err(PolicyStop::Port(error)) => assert!(error.is_instance("builtins.KeyError")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_provider_error_that_is_not_a_rejection_degrades_without_a_second_request() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Fails(
            vec![],
            llm_port_error(LlmError::new(LlmErrorKind::Timeout, "slow", None, None)),
        )],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert_eq!(
        degraded(&records),
        ["DIAG deep_strategy.plan_llm_error run=run-1 tenant=tenant-1 error=LLMTimeoutError"]
    );
    assert_eq!(e.specs.with(|s| s.len()), 1);
}

#[test]
fn a_call_that_refuses_to_open_is_handled_like_a_stream_that_fails() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Refuses(llm_port_error(LlmError::new(
            LlmErrorKind::Timeout,
            "x",
            None,
            None,
        )))],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert_eq!(degraded(&records).len(), 1);
}

#[test]
fn a_plan_request_that_overflows_the_window_degrades() {
    let mut e = engine(LoopConstants::default(), &["Read"], vec![]);
    e.request = LLMRequest::new("m", vec![fake_state::user(&"word ".repeat(2_000_000))]);
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    let warned = degraded(&records);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].starts_with("DIAG deep_strategy.plan_context_overflow "));
    // The request was built but never sent.
    assert!(!e.calls().contains(&"open".to_owned()));
}

// ---- deep: the prompted-JSON fallback --------------------------------------

#[test]
fn a_rejected_forced_tool_is_re_asked_as_prompted_json() {
    let e = engine(
        LoopConstants::default(),
        &["Read", "Write"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Deltas(vec![thinking("cot"), plan_text(good_plan())]),
        ],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok());
    assert_eq!(events.len(), 1);
    assert_eq!(
        warnings(&records),
        [
            "DIAG deep_strategy.plan_forced_rejected_fallback run=run-1 tenant=tenant-1 error=LLMProviderError"
        ]
    );
    let specs = e.specs.with(|s| s.clone());
    assert_eq!(specs.len(), 2);
    let rung = &specs[1];
    assert_eq!(
        (rung.call_purpose, rung.call_category),
        ("deep_plan_fallback", "planning")
    );
    assert!(
        rung.tools.is_empty() && rung.forced_tool_choice.is_none() && !rung.thinking_with_effort
    );
    assert_eq!(
        rung.response_format.as_ref().unwrap()["type"],
        json!("json_object")
    );
    // The instruction is appended as a user turn after the plan call's messages.
    assert_eq!(rung.messages.len(), 2);
    assert_eq!(rung.messages[1].role, MessageRole::User);
    // The CoT the rung produced is the recorded turn's reasoning.
    assert_eq!(
        e.history
            .with(|h| h[0].reasoning_content.clone())
            .as_deref(),
        Some("cot")
    );
    assert_eq!(
        e.calls(),
        [
            "plan_messages",
            "build:deep_plan",
            "manifest:deep_plan",
            "open",
            "build:deep_plan_fallback",
            "manifest:deep_plan_fallback",
            "open"
        ]
    );
}

#[test]
fn an_error_that_is_not_a_rejection_is_not_re_asked() {
    let verdict_without_fallback = rejected(ProviderFailureReason::ServerError, false);
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Fails(vec![], verdict_without_fallback)],
    );
    let (_, events, records) = run(&DeepStrategy, &e);
    assert!(events.is_empty());
    assert!(warnings(&records)[0].contains("plan_llm_error"));
    assert_eq!(e.specs.with(|s| s.len()), 1);
}

#[test]
fn a_rejected_json_object_rung_steps_down_to_plain_text() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Deltas(vec![plan_text(good_plan())]),
        ],
    );
    let (_, events, records) = run(&DeepStrategy, &e);
    assert_eq!(events.len(), 1);
    let specs = e.specs.with(|s| s.clone());
    assert_eq!(specs.len(), 3);
    assert!(specs[1].response_format.is_some() && specs[2].response_format.is_none());
    assert!(
        warnings(&records)
            .iter()
            .any(|w| w.contains("plan_fallback_format_rejected"))
    );
}

#[test]
fn the_plain_rung_failing_ends_the_ladder() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
        ],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert!(
        degraded(&records)
            .last()
            .unwrap()
            .contains("plan_fallback_llm_error")
    );
    assert_eq!(e.specs.with(|s| s.len()), 3);
}

#[test]
fn a_fallback_error_that_is_not_a_rejection_ends_the_ladder_at_once() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Fails(vec![], rejected(ProviderFailureReason::ServerError, false)),
        ],
    );
    let (_, events, records) = run(&DeepStrategy, &e);
    assert!(events.is_empty());
    assert!(
        degraded(&records)
            .last()
            .unwrap()
            .contains("plan_fallback_llm_error")
    );
    assert_eq!(e.specs.with(|s| s.len()), 2);
}

#[test]
fn an_accepted_rung_with_an_invalid_plan_is_not_retried_on_a_looser_one() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Deltas(vec![plan_text(
                json!({"plan": [], "next_tool": "Read", "task_complete": true}),
            )]),
        ],
    );
    let (result, events, records) = run(&DeepStrategy, &e);
    assert!(result.is_ok() && events.is_empty());
    assert_eq!(e.specs.with(|s| s.len()), 2);
    assert_eq!(
        degraded(&records).last().unwrap(),
        "DIAG deep_strategy.plan_fallback_unparsed run=run-1 tenant=tenant-1 response_format=json_object"
    );
    assert_eq!(e.stash.with(|s| s.clone()), None);
}

#[test]
fn a_plain_rung_that_yields_no_json_names_itself_in_the_warning() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Deltas(vec![text("no json here")]),
        ],
    );
    let (_, events, records) = run(&DeepStrategy, &e);
    assert!(events.is_empty());
    assert!(
        degraded(&records)
            .last()
            .unwrap()
            .ends_with("response_format=plain")
    );
}

#[test]
fn a_fallback_reply_with_thinking_tags_and_fences_is_read() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Deltas(vec![
                text("<think>draft {\"a\": 1}</think>"),
                text(&format!("```json\n{}\n```", good_plan())),
            ]),
        ],
    );
    let (_, events, _) = run(&DeepStrategy, &e);
    assert_eq!(events.len(), 1);
}

#[test]
fn a_provider_error_that_is_not_native_kind_propagates_from_the_fallback_too() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![
            Script::Fails(vec![], rejected(ProviderFailureReason::FormatError, true)),
            Script::Fails(vec![], port_error("builtins.KeyError", "boom")),
        ],
    );
    let (result, _, _) = run(&DeepStrategy, &e);
    assert!(matches!(result, Err(PolicyStop::Port(_))));
}

// ---- the closed consumer and the fallback test ------------------------------

#[test]
fn a_consumer_that_has_closed_stops_the_step_after_the_plan_call() {
    let e = engine(
        LoopConstants::default(),
        &["Read"],
        vec![Script::Deltas(vec![plan_delta(good_plan())])],
    );
    let rig = Rig::new();
    let result = block_on(DeepStrategy.prepare_turn(&rig.cx, &e, &e.bundle(), &mut ClosedSink));
    assert!(matches!(result, Err(PolicyStop::Closed)));
    // Nothing was recorded: the record follows the event.
    assert!(e.history.with(|h| h.is_empty()));
}

#[test]
fn only_a_rejection_the_adapter_classified_is_fallback_worthy() {
    let worthy = LlmError::new(
        LlmErrorKind::Provider,
        "x",
        None,
        Some({
            let mut v = ProviderFailure::new(ProviderFailureReason::FormatError, false, "m");
            v.should_fallback = true;
            v
        }),
    );
    assert!(is_fallback_worthy(&worthy));
    let not_flagged = LlmError::new(
        LlmErrorKind::Provider,
        "x",
        None,
        Some(ProviderFailure::new(
            ProviderFailureReason::FormatError,
            false,
            "m",
        )),
    );
    assert!(!is_fallback_worthy(&not_flagged));
    assert!(!is_fallback_worthy(&LlmError::new(
        LlmErrorKind::Provider,
        "x",
        None,
        None
    )));
}
