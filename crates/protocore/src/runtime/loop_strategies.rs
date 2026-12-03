// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/loop_strategies.py @ 0e80b0c.
//!
//! Agent loop strategies - Direct vs Deep (SGR) - for the harness modes.
//!
//! Two orthogonal axes drive the harness: the **loop strategy**
//! `{direct, deep}` (this module) and **native thinking** `{off, on}` (bounded
//! by `reasoning_effort`, threaded onto the request by the loop).
//!
//! The loop branches **once** on the run mode via [`select_strategy`] and
//! calls [`AgentLoop::prepare_turn`] immediately before the shared
//! assistant-message loop. Everything the mature loop already owns - context
//! build, tool dispatch, pairing, recovery, loop detection, the terminal gate
//! - stays SHARED; the strategy only contributes the **pre-action** step.
//!
//! * [`DirectStrategy`] - no pre-action step.
//! * [`DeepStrategy`] - a forced `Plan` tool call recorded as exactly one
//!   `REASONING_STEP` event, then the shared loop drives the real action.
//!
//! # What the loop supplies
//!
//! The reference reads the engine and `runtime/query.py`'s helpers directly.
//! Here [`StrategyEngine`] is the engine as a strategy sees it, and its
//! methods are the loop-owned primitives the Deep plan call needs (building
//! the outbound messages and the request, the manifest, the stream with its
//! idle watchdog, the engine's usage accounting). Those are the contract of
//! the loop that drives the turn; the decisions - what is asked, how the plan
//! is validated, what is recorded - are in this module.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::contracts::llm::{
    LLMRequest, LLMStreamEvent, LlmError, ProviderDelta, ProviderDeltaKind,
};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{
    ContentBlock, Message, MessageRole, TextBlock, ToolDefinition, ToolParameterSchema,
    ToolResultBlock, ToolUseBlock,
};
use crate::exec::emitter::Closed;
use crate::json_utils::encode::{DumpOptions, dumps_serde};
use crate::json_utils::parse::{DEFAULT_MAX_DEPTH, ParseError, parse_complete_json};
use crate::json_utils::value::Value as PyValue;
use crate::json_utils::{PyStr, strip_thinking, structured_json_candidates};
use crate::ports::drive::{CallCx, PortStream};
use crate::ports::llm::{StreamItem, StreamKind};
use crate::ports::{PortError, PortFuture};
use crate::runtime::context::manager::ContextBundle;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::request_budget::{BudgetError, fit_request_to_context};
use crate::runtime::turn_policies::{EventSink, PolicyResult, PolicyStop, await_port};
use crate::runtime::usage::{UsageDictError, py_int};

/// The logger of the reference module (`get_logger(__name__)`).
pub const LOGGER: &str = "protocore.runtime.loop_strategies";

// Internal Deep-mode forced call only - never in the standing surface; the
// REASONING_STEP payload keys (`plan`/`next_tool`/`task_complete`) are field
// names, not this tool name.
/// PascalCase per the tool-naming convention (tools-initiative A1, 2026-06-06). Internal Deep-mode
/// forced call only — never in the standing surface; the REASONING_STEP payload keys
/// (`plan`/`next_tool`/`task_complete`) are field names, not this tool name, and stay
/// unchanged.
pub const PLAN_TOOL_NAME: &str = "Plan";
/// `reasoning_summary` cap (chars) - measured at roughly +27 plan tokens.
pub const PLAN_SUMMARY_MAX_LENGTH: usize = 280;

/// `_DEEP_PLAN_REASONING_ATTR`: the engine attribute that carries the plan
/// stream's reasoning from the fetch to `_append_plan_turn`.
pub const DEEP_PLAN_REASONING_ATTR: &str = "_deep_plan_reasoning";

/// The tool result the plan turn is answered with.
const PLAN_RECORDED_TEXT: &str = "Plan recorded. Now perform the planned next_tool. \
If the task needs real sources/citations, delegate source-gathering to a configured subagent if one is \
available (see your subagent catalog) and cite ONLY tool-returned URLs \u{2014} never write sources, authors, \
titles, DOIs, or provenance from memory; if you cannot reach a requested count from real hits, say so \
and stop. When you report results, reference any written/read file by its path plus a short summary; \
do NOT paste a file's full body or a large Read/tool output into the final answer (quote at most a few \
lines).";

/// `_PLAN_FALLBACK_RESPONSE_FORMATS`: `json_object` and plain are the two rungs
/// every provider that rejects `json_schema` survives, most constrained first.
pub fn plan_fallback_response_formats() -> [Option<Map<String, Value>>; 2] {
    let mut json_object = Map::new();
    json_object.insert("type".to_owned(), Value::from("json_object"));
    [Some(json_object), None]
}

/// Return the OpenAI-style forced `plan` tool schema (stand verbatim).
///
/// `surface_names` constrains `next_tool` to an `enum` of the live per-turn
/// surface so the model can only plan a tool it can actually call.
/// `include_summary` prepends an optional short `reasoning_summary` field.
pub fn plan_tool_schema(surface_names: &[String], include_summary: bool) -> Value {
    let mut props = Map::new();
    if include_summary {
        props.insert(
            "reasoning_summary".to_owned(),
            json!({"type": "string", "maxLength": PLAN_SUMMARY_MAX_LENGTH}),
        );
    }
    props.insert(
        "plan".to_owned(),
        json!({"type": "array", "items": {"type": "string"}, "minItems": 1}),
    );
    props.insert(
        "next_tool".to_owned(),
        json!({"type": "string", "enum": surface_names}),
    );
    props.insert("task_complete".to_owned(), json!({"type": "boolean"}));
    let mut required: Vec<&str> = Vec::new();
    if include_summary {
        required.push("reasoning_summary");
    }
    required.extend(["plan", "next_tool", "task_complete"]);
    json!({
        "type": "function",
        "function": {
            "name": PLAN_TOOL_NAME,
            "description": "Record reasoning before acting: an ordered plan and the single next tool to call.",
            "parameters": {
                "type": "object",
                "properties": props,
                "required": required,
                "additionalProperties": false,
            },
        },
    })
}

/// Adapt the plan schema to the core [`ToolDefinition`] carried on
/// `LLMRequest.tools`. The host adapter renders this to the OpenAI tool
/// shape; the forced `tool_choice` is what enforces.
pub fn plan_tool_definition(surface_names: &[String], include_summary: bool) -> ToolDefinition {
    let schema = plan_tool_schema(surface_names, include_summary);
    let function = &schema["function"];
    let params = &function["parameters"];
    let mut definition = ToolParameterSchema {
        schema_type: "object".to_owned(),
        properties: params["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
        required: params["required"]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        // The plan schema freezes `additionalProperties: false`: carried onto
        // the live tool entry so a strict-capable adapter forbids extra
        // model-invented fields.
        additional_properties: params["additionalProperties"].as_bool(),
        chunkable_content_mutation: None,
    };
    definition.schema_type = "object".to_owned();
    ToolDefinition::new(
        function["name"].as_str().unwrap_or(PLAN_TOOL_NAME),
        function["description"].as_str().unwrap_or_default(),
        definition,
    )
}

// --- the engine as a strategy sees it ---------------------------------------

/// What one Deep plan request asks of the loop's request builder
/// (`build_llm_request` plus `_observability_context`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PlanRequestSpec {
    /// The messages of the plan request.
    pub messages: Vec<Message>,
    /// The tools it advertises.
    pub tools: Vec<ToolDefinition>,
    /// Its output limit.
    pub max_tokens: i64,
    /// `forced_tool_choice=PLAN_TOOL_NAME` on the forced call, none on the
    /// fallback rungs.
    pub forced_tool_choice: Option<String>,
    /// `thinking_enabled=True` with `reasoning_effort=engine.
    /// effective_reasoning_effort` on the forced call (native CoT bounded so
    /// the plan is not truncated); the fallback rungs ship neither.
    pub thinking_with_effort: bool,
    /// The fallback rung's `response_format`.
    pub response_format: Option<Map<String, Value>>,
    /// `call_purpose` of the observability context.
    pub call_purpose: &'static str,
    /// `call_category`: the planning pass says so.
    pub call_category: &'static str,
}

/// How the engine accounts the plan call's usage: the four counts of
/// [`StrategyEngine::charge_plan_usage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanUsage {
    /// Input tokens.
    pub input_tokens: i64,
    /// Output tokens.
    pub output_tokens: i64,
    /// Input tokens read from the cache.
    pub cache_read_tokens: i64,
    /// Input tokens written to the cache.
    pub cache_creation_tokens: i64,
}

/// The engine as a loop strategy sees it: reads of the run, and the
/// loop-owned primitives the Deep plan call is built from. Every method is
/// the one thing the reference's engine or `runtime/query.py` does there.
pub trait StrategyEngine: Send + Sync {
    /// `engine.config.rc`.
    fn rc(&self) -> Arc<LoopConstants>;
    /// `engine.config.run_id`.
    fn run_id(&self) -> String;
    /// `engine.config.tenant_id`.
    fn tenant_id(&self) -> String;
    /// `engine.turn_id()`.
    fn turn_id(&self) -> Result<String, PortError>;
    /// `engine.new_tool_call_id()`.
    fn new_tool_call_id(&self) -> String;
    /// `engine.history.append(message)`.
    fn append_history(&self, message: Message) -> Result<(), PortError>;

    /// The plan call's outbound messages, assembled on the SAME wire path the
    /// action stream uses: `_prepend_system_sections(context.
    /// system_prompt_sections, context.messages)`, then the unconditional
    /// `_repair_outbound_tool_pairing` (placeholder `engine.prompt_text(
    /// "tool_result_pairing_repair")`), then `_normalize_outbound_system_
    /// messages` with its once-per-engine warning (the vLLM-400 backstop).
    fn plan_messages(
        &self,
        cx: &CallCx,
        context: &ContextBundle,
    ) -> Result<Vec<Message>, PortError>;
    /// `build_llm_request(model=engine.effective_model_name, ...)` for `spec`.
    fn build_plan_request(&self, spec: PlanRequestSpec) -> Result<LLMRequest, PortError>;
    /// `await _manifest_request(engine, request, call_purpose=...)`.
    fn manifest_request<'a>(
        &'a self,
        cx: &'a CallCx,
        request: &'a LLMRequest,
        call_purpose: &'static str,
    ) -> BoxFuture<'a, Result<(), PortError>>;
    /// `_iter_with_idle_watchdog(_normalised_deltas(engine.llm.stream_with_
    /// tools(request)), ...)` with the rc's idle, stall, reasoning-idle and
    /// first-delta budgets. Errors of the call and of the stream surface from
    /// the stream's `next`, or from here when the call itself raises.
    fn open_plan_stream<'a>(
        &'a self,
        cx: &'a CallCx,
        request: LLMRequest,
    ) -> BoxFuture<'a, Result<Box<dyn PortStream<ProviderDelta> + 'a>, PortError>>;
    /// The error as the provider-error family when it is one (`except
    /// LLMError`); `None` for anything else, a cancellation included.
    ///
    /// The default reads a native [`LlmError`] carried as the exception's
    /// origin, else the class chain; a binding whose errors are Python
    /// exceptions overrides it to read the `classified` verdict they carry.
    fn as_llm_error(&self, error: &PortError) -> Option<LlmError> {
        llm_error_of(error)
    }
    /// Fold the plan call's usage into the engine: `engine.total_usage.add(
    /// ...)`, the tree-cumulative `run_state.ensure_run_work_ledger(rc).
    /// charge_tokens(input, output)` and, when `config.cache_observer` is
    /// set, `record_run_cache_hit_rate(tenant_id=..., cache_read_tokens=...,
    /// prompt_tokens=input_tokens, cache_breakpoint_count=0)`.
    fn charge_plan_usage(&self, usage: PlanUsage) -> Result<(), PortError>;
    /// `setattr(engine, "_deep_plan_reasoning", text)`: the CoT of the plan
    /// stream, stashed for [`DeepStrategy::append_plan_turn`].
    fn stash_plan_reasoning(&self, reasoning: String);
    /// Read and clear `_deep_plan_reasoning`; `None` when it was never set.
    fn take_plan_reasoning(&self) -> Option<String>;
}

/// `[t.name for t in context.tools]`: the live per-turn surface.
pub fn surface_names(context: &ContextBundle) -> Vec<String> {
    context.tools.iter().map(|tool| tool.name.clone()).collect()
}

/// An [`LlmError`] out of a port error: the native one the exception carries
/// (a native error, or the host's error read where it was raised), else the
/// family member its class chain names (with no verdict).
pub fn llm_error_of(error: &PortError) -> Option<LlmError> {
    let raised = error.raised();
    if let Some(read) = raised
        .native()
        .and_then(|native| native.downcast_ref::<LlmError>())
    {
        return Some(read.clone());
    }
    if let Some(native) = raised
        .origin()
        .and_then(|origin| origin.downcast_ref::<LlmError>())
    {
        return Some(native.clone());
    }
    crate::contracts::llm::LlmErrorKind::of_raised(raised)
        .map(|kind| LlmError::new(kind, raised.message().to_owned(), None, None))
}

/// True iff the adapter classified this error as fallback-worthy.
///
/// An OpenAI-compatible adapter attaches a `classified` verdict to every
/// raised `LLMError`; a DeepSeek-class strict forced-tool / `json_schema` HTTP
/// 400 classifies as `format_error` whose `should_fallback` flag is `True`.
/// The verdict is read, never a provider name; an error with no verdict (or a
/// transient one) does not trigger the prompted-JSON fallback.
///
/// `getattr(exc.classified, "should_fallback", False)`: the verdict's own
/// flag as the host's object carries it (`classified_fields`, read off any
/// duck-typed verdict), else the typed verdict's.
pub fn is_fallback_worthy(error: &LlmError) -> bool {
    if let Some(fields) = error.classified_fields.as_deref() {
        return fields.should_fallback.unwrap_or(false);
    }
    error
        .classified
        .as_ref()
        .is_some_and(|verdict| verdict.should_fallback)
}

// --- strategies --------------------------------------------------------------

/// Per-turn loop strategy seam. [`prepare_turn`](Self::prepare_turn) runs
/// ONCE per turn, before the shared assistant-message loop; it hands any
/// pre-action events to `out` and leaves its work in the engine's history.
pub trait AgentLoop: Send + Sync {
    /// Yield any pre-action events; the returned context is read via `engine` state mutated here
    /// (history) + a fresh `ContextManager.build_context`. Declared without `async def` per the
    /// async-iterator Protocol convention.
    fn prepare_turn<'a>(
        &'a self,
        cx: &'a CallCx,
        engine: &'a dyn StrategyEngine,
        context: &'a ContextBundle,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult>;
}

/// Direct mode - no pre-action step (the native-thinking axis is threaded
/// into the request by the loop, not a strategy concern).
#[derive(Clone, Copy, Debug, Default)]
pub struct DirectStrategy;

impl AgentLoop for DirectStrategy {
    fn prepare_turn<'a>(
        &'a self,
        _cx: &'a CallCx,
        _engine: &'a dyn StrategyEngine,
        _context: &'a ContextBundle,
        _out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Deep (SGR) mode - one forced `plan` step -> `REASONING_STEP` -> action.
///
/// The plan step is the stand's first call: `tool_choice=plan` over a
/// plan-only surface with native CoT on (bounded by `reasoning_effort`). Its
/// parsed args become exactly one `REASONING_STEP` event and a recorded
/// planning turn; the shared loop then drives the real action with the full
/// surface. The plan never dispatches a side-effecting tool itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct DeepStrategy;

impl AgentLoop for DeepStrategy {
    fn prepare_turn<'a>(
        &'a self,
        cx: &'a CallCx,
        engine: &'a dyn StrategyEngine,
        context: &'a ContextBundle,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            let surface_names = surface_names(context);
            if surface_names.is_empty() {
                // No surface to plan over (e.g. an empty-policy tenant). Skip
                // the plan step rather than force an enum-less tool - the
                // shared loop still runs.
                tracing::warn!(
                    target: LOGGER,
                    "DIAG deep_strategy.plan_skipped_empty_surface run={} tenant={}",
                    engine.run_id(),
                    engine.tenant_id(),
                );
                return Ok(());
            }
            let Some(plan_args) = self.fetch_plan(cx, engine, context, &surface_names).await?
            else {
                // The forced plan call yielded no parseable tool args. Degrade
                // to the shared loop (which still acts) rather than wedging.
                tracing::warn!(
                    target: LOGGER,
                    "DIAG deep_strategy.plan_unparsed run={} tenant={}",
                    engine.run_id(),
                    engine.tenant_id(),
                );
                return Ok(());
            };
            // Emit exactly one REASONING_STEP carrying the structured plan.
            let event = TurnEvent::new(
                EventType::ReasoningStep,
                engine.run_id(),
                self.reasoning_step_payload(engine, &plan_args)?,
            );
            out.emit(event).await.map_err(|Closed| PolicyStop::Closed)?;
            // Record the plan into history so the action turn sees it as
            // context. The tool_use is paired with a synthetic tool_result so
            // the outbound wire stays pairing-valid.
            self.append_plan_turn(engine, &plan_args)?;
            Ok(())
        })
    }
}

impl DeepStrategy {
    /// Run the forced single `plan` tool call; return its parsed args.
    ///
    /// Only the FINAL parsed tool args are needed; the native CoT continues
    /// to flow as `thinking` deltas and is not re-emitted here.
    pub async fn fetch_plan(
        &self,
        cx: &CallCx,
        engine: &dyn StrategyEngine,
        context: &ContextBundle,
        surface_names: &[String],
    ) -> Result<Option<Map<String, Value>>, PortError> {
        let rc = engine.rc();
        let include_summary = rc.agent_deep_plan_include_summary;
        let plan_tool = plan_tool_definition(surface_names, include_summary);
        let full_messages = engine.plan_messages(cx, context)?;
        let max_tokens = plan_max_tokens(&rc, Some(context.budgets.max_context));
        let request = engine.build_plan_request(PlanRequestSpec {
            messages: full_messages.clone(),
            tools: vec![plan_tool],
            max_tokens,
            // Force the plan tool natively: what ENFORCES the schema.
            forced_tool_choice: Some(PLAN_TOOL_NAME.to_owned()),
            // Deep mode = native CoT ON, bounded by reasoning_effort so the
            // plan call does not get its answer truncated.
            thinking_with_effort: true,
            response_format: None,
            // This is the planning pass, so it says so. Labelling it
            // correctly does NOT make it route: the engine holds one
            // provider and builds this request through it.
            call_purpose: "deep_plan",
            call_category: "planning",
        })?;
        let request = match fit_request_to_context(request, &rc) {
            Ok(request) => request,
            Err(BudgetError::ContextWindowExceeded(exc)) => {
                tracing::warn!(
                    target: LOGGER,
                    "DIAG deep_strategy.plan_context_overflow run={} tenant={} error={}",
                    engine.run_id(),
                    engine.tenant_id(),
                    exc.kind.class_name(),
                );
                return Ok(None);
            }
            Err(BudgetError::Port(error)) => return Err(error),
        };

        // Only the forced `plan` tool's final args are accepted: a
        // misbehaving provider could echo a different tool name; never let a
        // non-plan tool's input masquerade as the SGR plan. The plan call id
        // is tracked so a streamed tool_name only on the start delta still
        // matches the final-args delta.
        let mut plan_call_id: Option<String> = None;
        let mut raw_args: Option<Map<String, Value>> = None;
        // The plan stream's native CoT, accumulated as the main assistant
        // stream accumulates `reasoning_buffer`; threaded to the recorded
        // planning turn so deepseek thinking-mode does not 400 on the ACTION
        // turn.
        let mut reasoning_parts: Vec<String> = Vec::new();
        engine.manifest_request(cx, &request, "deep_plan").await?;
        let streamed: Result<(), PortError> = async {
            let mut stream = engine.open_plan_stream(cx, request).await?;
            while let Some(delta) = await_port(cx, stream.next(cx)).await? {
                // Account the plan call's token usage so deep runs do not
                // undercount billing/cache metrics by the pre-action call.
                if delta.kind == ProviderDeltaKind::Usage
                    && let Some(usage) = delta.usage.as_ref().filter(|usage| !usage.is_empty())
                {
                    record_plan_usage(engine, usage)?;
                    continue;
                }
                if delta.kind == ProviderDeltaKind::Thinking
                    && let Some(content) = delta.content.as_ref().filter(|c| !c.is_empty())
                {
                    reasoning_parts.push(content.clone());
                    continue;
                }
                if delta.tool_name.as_deref() == Some(PLAN_TOOL_NAME)
                    && delta
                        .tool_call_id
                        .as_deref()
                        .is_some_and(|id| !id.is_empty())
                {
                    plan_call_id = delta.tool_call_id.clone();
                }
                let is_plan = delta.tool_name.as_deref() == Some(PLAN_TOOL_NAME)
                    || (plan_call_id.is_some() && delta.tool_call_id == plan_call_id);
                if is_plan && let Some(args) = &delta.tool_input_final {
                    raw_args = Some(args.clone());
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = streamed {
            // A provider stall/error on the plan call must NOT leak an
            // uncaught exception type out of `prepare_turn`.
            let Some(exc) = engine.as_llm_error(&error) else {
                return Err(error);
            };
            // Provider-robust fallback: a strict forced-tool / `json_schema`
            // REJECTION (DeepSeek-class HTTP 400) is a fallback-worthy
            // provider error. For ONLY those errors, re-elicit the plan
            // WITHOUT the forced tool / strict schema (prompted JSON).
            if is_fallback_worthy(&exc) {
                tracing::warn!(
                    target: LOGGER,
                    "DIAG deep_strategy.plan_forced_rejected_fallback run={} tenant={} error={}",
                    engine.run_id(),
                    engine.tenant_id(),
                    exc.kind.class_name(),
                );
                return self
                    .fetch_plan_fallback(
                        cx,
                        engine,
                        full_messages,
                        surface_names,
                        include_summary,
                        max_tokens,
                    )
                    .await;
            }
            // Any other provider stall/error: degrade to the shared action
            // loop (which surfaces the SAME failure through the mature path).
            tracing::warn!(
                target: LOGGER,
                "DIAG deep_strategy.plan_llm_error run={} tenant={} error={}",
                engine.run_id(),
                engine.tenant_id(),
                exc.kind.class_name(),
            );
            return Ok(None);
        }
        let validated =
            Self::validated_plan_args(raw_args.as_ref(), surface_names, include_summary);
        if validated.is_some() {
            // Stash the captured CoT ONLY when a valid plan will be recorded:
            // the degrade path records no plan turn, so no stale reasoning is
            // left on the engine.
            engine.stash_plan_reasoning(reasoning_parts.concat());
        }
        Ok(validated)
    }

    /// Re-elicit the SGR plan as PROMPTED JSON when the forced tool is rejected.
    ///
    /// Used only after the forced `Plan` tool call raised a fallback-worthy
    /// provider error. The plan object is requested in a synthetic
    /// instruction with NO `tools` and NO forced `tool_choice`. The
    /// `json_object` response format is tried first, then plain text,
    /// stepping down only on a further fallback-worthy rejection. Returns
    /// `None` if every rung fails to yield a parseable, schema-valid plan.
    ///
    /// Native CoT is NOT requested here; any `<think>` the model still emits
    /// is stripped before the parse.
    pub async fn fetch_plan_fallback(
        &self,
        cx: &CallCx,
        engine: &dyn StrategyEngine,
        full_messages: Vec<Message>,
        surface_names: &[String],
        include_summary: bool,
        max_tokens: i64,
    ) -> Result<Option<Map<String, Value>>, PortError> {
        let rc = engine.rc();
        let instruction = plan_fallback_instruction(surface_names, include_summary);
        let mut fallback_messages = full_messages;
        fallback_messages.push(Message::new(
            MessageRole::User,
            vec![ContentBlock::Text(TextBlock::new(instruction))],
        ));
        // `response_format` is a plain wire field for OpenAI-compatible
        // endpoints; `None` means the rung ships none.
        for response_format in plan_fallback_response_formats() {
            let request = engine.build_plan_request(PlanRequestSpec {
                messages: fallback_messages.clone(),
                tools: Vec::new(),
                max_tokens,
                forced_tool_choice: None,
                thinking_with_effort: false,
                response_format: response_format.clone(),
                call_purpose: "deep_plan_fallback",
                call_category: "planning",
            })?;
            let request = match fit_request_to_context(request, &rc) {
                Ok(request) => request,
                Err(BudgetError::ContextWindowExceeded(exc)) => {
                    tracing::warn!(
                        target: LOGGER,
                        "DIAG deep_strategy.plan_fallback_context_overflow run={} tenant={} error={}",
                        engine.run_id(),
                        engine.tenant_id(),
                        exc.kind.class_name(),
                    );
                    return Ok(None);
                }
                Err(BudgetError::Port(error)) => return Err(error),
            };
            let mut text_parts: Vec<String> = Vec::new();
            // Any native CoT the fallback rung emits: the `json_object` rung
            // keeps CoT off, but the plain rung may still produce `thinking`
            // deltas; threaded to the planning turn (deepseek echo contract).
            let mut reasoning_parts: Vec<String> = Vec::new();
            engine
                .manifest_request(cx, &request, "deep_plan_fallback")
                .await?;
            let streamed: Result<(), PortError> = async {
                let mut stream = engine.open_plan_stream(cx, request).await?;
                while let Some(delta) = await_port(cx, stream.next(cx)).await? {
                    if delta.kind == ProviderDeltaKind::Usage
                        && let Some(usage) = delta.usage.as_ref().filter(|usage| !usage.is_empty())
                    {
                        record_plan_usage(engine, usage)?;
                        continue;
                    }
                    if delta.kind == ProviderDeltaKind::Thinking
                        && let Some(content) = delta.content.as_ref().filter(|c| !c.is_empty())
                    {
                        reasoning_parts.push(content.clone());
                        continue;
                    }
                    if delta.kind == ProviderDeltaKind::Text
                        && let Some(content) = delta.content.as_ref().filter(|c| !c.is_empty())
                    {
                        text_parts.push(content.clone());
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = streamed {
                let Some(exc) = engine.as_llm_error(&error) else {
                    return Err(error);
                };
                if is_fallback_worthy(&exc) && response_format.is_some() {
                    // This rung's `response_format` was itself rejected; step
                    // down to the next (plain) rung. A non-fallback-worthy
                    // error (or the plain rung failing) stops the ladder.
                    tracing::warn!(
                        target: LOGGER,
                        "DIAG deep_strategy.plan_fallback_format_rejected run={} tenant={} error={}",
                        engine.run_id(),
                        engine.tenant_id(),
                        exc.kind.class_name(),
                    );
                    continue;
                }
                tracing::warn!(
                    target: LOGGER,
                    "DIAG deep_strategy.plan_fallback_llm_error run={} tenant={} error={}",
                    engine.run_id(),
                    engine.tenant_id(),
                    exc.kind.class_name(),
                );
                return Ok(None);
            }
            // The rung's CALL SUCCEEDED (the provider ACCEPTED the request).
            // The step-down ladder is REJECTION-only: a rung the provider
            // accepted is the authoritative plan attempt. If its text fails to
            // parse OR validation rejects it, the plan is INVALID and must be
            // REJECTED - NOT retried on the looser plain rung (which could
            // accept a DIFFERENT, hallucinated plan).
            let parsed = parse_plan_text(&text_parts.concat())?;
            let validated =
                Self::validated_plan_args(parsed.as_ref(), surface_names, include_summary);
            let Some(validated) = validated else {
                tracing::warn!(
                    target: LOGGER,
                    "DIAG deep_strategy.plan_fallback_unparsed run={} tenant={} response_format={}",
                    engine.run_id(),
                    engine.tenant_id(),
                    match &response_format {
                        Some(format) => format
                            .get("type")
                            .map(py_str_of)
                            .unwrap_or_else(|| "None".to_owned()),
                        None => "plain".to_owned(),
                    },
                );
                return Ok(None);
            };
            // Stash the captured CoT for the planning turn; typically empty
            // on the json_object rung, in which case the summary/placeholder
            // fallback is used.
            engine.stash_plan_reasoning(reasoning_parts.concat());
            return Ok(Some(validated));
        }
        Ok(None)
    }

    /// Validate + CANONICALIZE parsed plan args against the plan schema.
    ///
    /// Returns a NEW map containing only the plan schema keys (`plan`,
    /// `next_tool`, `task_complete`, and `reasoning_summary` when the summary
    /// variant is on) - so even if a provider ignores the strict
    /// `additionalProperties: false` and echoes extra keys, those never reach
    /// history / snapshots / future prompts. `None` when the payload violates
    /// the schema: `plan` must be a non-empty list of strings, `next_tool`
    /// one of the live surface, `task_complete` a real bool, and
    /// `reasoning_summary` a bounded string - REQUIRED when `include_summary`,
    /// optional+bounded otherwise.
    pub fn validated_plan_args(
        raw_args: Option<&Map<String, Value>>,
        surface_names: &[String],
        include_summary: bool,
    ) -> Option<Map<String, Value>> {
        let raw_args = raw_args?;
        let plan = raw_args.get("plan").and_then(Value::as_array)?;
        if plan.is_empty() || !plan.iter().all(Value::is_string) {
            return None;
        }
        let next_tool = raw_args.get("next_tool")?;
        let named = next_tool
            .as_str()
            .is_some_and(|name| surface_names.iter().any(|known| known == name));
        if !named {
            return None;
        }
        let task_complete = raw_args.get("task_complete")?.as_bool()?;
        let mut canonical = Map::new();
        canonical.insert("plan".to_owned(), Value::Array(plan.clone()));
        canonical.insert("next_tool".to_owned(), next_tool.clone());
        canonical.insert("task_complete".to_owned(), Value::Bool(task_complete));
        let summary = raw_args.get("reasoning_summary").filter(|v| !v.is_null());
        if include_summary {
            // The summary variant marks `reasoning_summary` required.
            let text = summary?.as_str()?;
            if text.chars().count() > PLAN_SUMMARY_MAX_LENGTH {
                return None;
            }
            canonical.insert("reasoning_summary".to_owned(), Value::from(text));
        } else if let Some(summary) = summary {
            // Lean variant: tolerate a bounded summary if the model still
            // sent one, but drop an over-long / wrong-typed value rather than
            // reject.
            if let Some(text) = summary.as_str()
                && text.chars().count() <= PLAN_SUMMARY_MAX_LENGTH
            {
                canonical.insert("reasoning_summary".to_owned(), Value::from(text));
            }
        }
        Some(canonical)
    }

    /// The payload of the one `REASONING_STEP` event.
    pub fn reasoning_step_payload(
        &self,
        engine: &dyn StrategyEngine,
        plan_args: &Map<String, Value>,
    ) -> Result<Map<String, Value>, PortError> {
        let mut payload = Map::new();
        payload.insert("turn_id".to_owned(), Value::from(engine.turn_id()?));
        payload.insert(
            "plan".to_owned(),
            plan_args
                .get("plan")
                .filter(|plan| plan.is_array())
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new())),
        );
        payload.insert(
            "next_tool".to_owned(),
            plan_args.get("next_tool").cloned().unwrap_or(Value::Null),
        );
        payload.insert(
            "task_complete".to_owned(),
            Value::Bool(py_truthy(
                plan_args
                    .get("task_complete")
                    .unwrap_or(&Value::Bool(false)),
            )),
        );
        if let Some(summary) = plan_args.get("reasoning_summary").and_then(Value::as_str)
            && !summary.is_empty()
        {
            payload.insert("reasoning_summary".to_owned(), Value::from(summary));
        }
        Ok(payload)
    }

    /// Append the plan as a paired tool_use + tool_result so the recorded
    /// intent is visible to the action turn AND the wire stays pairing-valid.
    ///
    /// The synthetic tool_result is a non-error acknowledgement; the plan tool
    /// has NO external side effect, so this never touches the workspace /
    /// answer plane. The planning-turn assistant message ALWAYS carries a
    /// non-empty `reasoning_content` (DeepSeek thinking-mode rejects the
    /// ACTION turn otherwise); no provider-name branch.
    pub fn append_plan_turn(
        &self,
        engine: &dyn StrategyEngine,
        plan_args: &Map<String, Value>,
    ) -> Result<(), PortError> {
        let plan_call_id = engine.new_tool_call_id();
        let mut assistant = Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: plan_call_id.clone(),
                name: PLAN_TOOL_NAME.to_owned(),
                arguments_json: dumps_serde(
                    &Value::Object(plan_args.clone()),
                    DumpOptions {
                        ensure_ascii: false,
                        ..DumpOptions::default()
                    },
                ),
            })],
        );
        assistant.reasoning_content = Some(Self::plan_turn_reasoning(
            engine.take_plan_reasoning(),
            plan_args,
        ));
        engine.append_history(assistant)?;
        let mut result = ToolResultBlock::new(plan_call_id, PLAN_RECORDED_TEXT);
        result.is_error = false;
        engine.append_history(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(result)],
        ))
    }

    /// Resolve the NON-EMPTY `reasoning_content` for the planning turn.
    ///
    /// Fallback chain (the field must be PRESENT + non-empty, not verbatim
    /// CoT): the reasoning the plan stream produced (`captured`, consumed and
    /// cleared by the caller so it never leaks to a later turn); else the
    /// plan's `reasoning_summary`; else a minimal bilingual placeholder naming
    /// the planned `next_tool`. NEVER returns an empty string.
    pub fn plan_turn_reasoning(captured: Option<String>, plan_args: &Map<String, Value>) -> String {
        if let Some(captured) = captured
            && !crate::runtime::stale_result_trim::py_strip(&captured).is_empty()
        {
            return captured;
        }
        if let Some(summary) = plan_args.get("reasoning_summary").and_then(Value::as_str)
            && !crate::runtime::stale_result_trim::py_strip(summary).is_empty()
        {
            return summary.to_owned();
        }
        let next_tool_label = match plan_args.get("next_tool").and_then(Value::as_str) {
            Some(name) if !name.is_empty() => name,
            _ => "\u{2014}",
        };
        // Bilingual (EN + RU) per the multilingual-prompt convention.
        format!(
            "Planned next step: call {next_tool_label}. / \
             \u{417}\u{430}\u{43f}\u{43b}\u{430}\u{43d}\u{438}\u{440}\u{43e}\u{432}\u{430}\u{43d} \
             \u{441}\u{43b}\u{435}\u{434}\u{443}\u{44e}\u{449}\u{438}\u{439} \u{448}\u{430}\u{433}: \
             \u{432}\u{44b}\u{437}\u{432}\u{430}\u{442}\u{44c} {next_tool_label}."
        )
    }
}

/// `str(value)` of a JSON string, else its JSON text (used for a log field).
fn py_str_of(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => crate::json_utils::marker::text(other),
    }
}

/// Python truthiness of a JSON value.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The counts of a usage envelope, read as the action stream reads them:
/// `cache_read_input_tokens or cache_read_tokens or cached_tokens`, each
/// through `int(...)`.
pub fn plan_usage_of(usage: &Map<String, Value>) -> Result<PlanUsage, UsageDictError> {
    let pick = |key: &str| usage.get(key).cloned().unwrap_or(Value::from(0));
    let first = pick("cache_read_input_tokens");
    let cache_read_value = if py_truthy(&first) {
        first
    } else {
        let second = pick("cache_read_tokens");
        if py_truthy(&second) {
            second
        } else {
            pick("cached_tokens")
        }
    };
    let cache_read_tokens = py_int(&cache_read_value)?;
    let cache_creation_tokens = py_int(&pick("cache_creation_input_tokens"))?;
    let input_tokens = py_int(&pick("input_tokens"))?;
    let output_tokens = py_int(&pick("output_tokens"))?;
    Ok(PlanUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens,
    })
}

/// `DeepStrategy._record_plan_usage`: fold the plan call's usage envelope
/// into the engine, with the same arithmetic as the action stream.
pub fn record_plan_usage(
    engine: &dyn StrategyEngine,
    usage: &Map<String, Value>,
) -> Result<(), PortError> {
    let counts = plan_usage_of(usage).map_err(|error| match error {
        UsageDictError::ValueError(message) => PortError::exception(
            [
                "builtins.ValueError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            message,
        ),
        UsageDictError::TypeError(message) => PortError::exception(
            [
                "builtins.TypeError",
                "builtins.Exception",
                "builtins.BaseException",
            ],
            message,
        ),
    })?;
    // As the action stream: a count past what a report may state is the
    // native engine's `OverflowError`, before anything was added.
    for (key, count) in [
        ("input_tokens", counts.input_tokens),
        ("output_tokens", counts.output_tokens),
        ("cache_read_tokens", counts.cache_read_tokens),
        ("cache_creation_tokens", counts.cache_creation_tokens),
    ] {
        if count.unsigned_abs() > crate::runtime::usage::USAGE_COUNT_LIMIT.unsigned_abs() {
            return Err(crate::runtime::query::stream::usage_overflow(format!(
                "the plan call's usage {key} is {count}, past {}, the largest count a native \
                 engine reads",
                crate::runtime::usage::USAGE_COUNT_LIMIT
            )));
        }
    }
    engine.charge_plan_usage(counts)
}

/// Render the prompted-JSON plan instruction for the no-forced-tool fallback.
///
/// Describes the SAME `{plan, next_tool, task_complete[, reasoning_summary]}`
/// shape the forced `Plan` tool enforces, plus the allowed `next_tool` enum
/// (the live surface). Bilingual (EN + RU). The literal word `json` is present
/// so DeepSeek's `response_format={"type":"json_object"}` mode accepts the
/// request. The model only RECORDS intent here - the shared action loop drives
/// the real tool.
pub fn plan_fallback_instruction(surface_names: &[String], include_summary: bool) -> String {
    let enum_text = surface_names.join(", ");
    let summary_field_en = if include_summary {
        format!(
            "  \"reasoning_summary\": a short string (<={PLAN_SUMMARY_MAX_LENGTH} chars) summarising your reasoning,\n"
        )
    } else {
        String::new()
    };
    let summary_field_ru = if include_summary {
        format!(
            "  \"reasoning_summary\": \u{43a}\u{43e}\u{440}\u{43e}\u{442}\u{43a}\u{430}\u{44f} \u{441}\u{442}\u{440}\u{43e}\u{43a}\u{430} (<={PLAN_SUMMARY_MAX_LENGTH} \u{441}\u{438}\u{43c}\u{432}\u{43e}\u{43b}\u{43e}\u{432}) \u{441} \u{43a}\u{440}\u{430}\u{442}\u{43a}\u{438}\u{43c} \u{43e}\u{431}\u{43e}\u{441}\u{43d}\u{43e}\u{432}\u{430}\u{43d}\u{438}\u{435}\u{43c},\n"
        )
    } else {
        String::new()
    };
    format!(
        "Before acting, record your reasoning as a SINGLE json object and nothing else (no prose, no markdown fences). The json object must have exactly these fields:\n\
         \x20 \"plan\": a non-empty array of short ordered step strings,\n\
         {summary_field_en}\
         \x20 \"next_tool\": the single next tool to call \u{2014} one of [{enum_text}],\n\
         \x20 \"task_complete\": a boolean (true if no tool call is needed).\n\
         Do NOT call any tool now; only return the json plan object.\n\
         \n\
         \u{41f}\u{440}\u{435}\u{436}\u{434}\u{435} \u{447}\u{435}\u{43c} \u{434}\u{435}\u{439}\u{441}\u{442}\u{432}\u{43e}\u{432}\u{430}\u{442}\u{44c}, \u{437}\u{430}\u{43f}\u{438}\u{448}\u{438} \u{440}\u{430}\u{441}\u{441}\u{443}\u{436}\u{434}\u{435}\u{43d}\u{438}\u{435} \u{43a}\u{430}\u{43a} \u{41e}\u{414}\u{418}\u{41d} json-\u{43e}\u{431}\u{44a}\u{435}\u{43a}\u{442} \u{438} \u{43d}\u{438}\u{447}\u{435}\u{433}\u{43e} \u{431}\u{43e}\u{43b}\u{44c}\u{448}\u{435} (\u{431}\u{435}\u{437} \u{442}\u{435}\u{43a}\u{441}\u{442}\u{430} \u{438} markdown). \u{41f}\u{43e}\u{43b}\u{44f} json-\u{43e}\u{431}\u{44a}\u{435}\u{43a}\u{442}\u{430} \u{441}\u{442}\u{440}\u{43e}\u{433}\u{43e}:\n\
         \x20 \"plan\": \u{43d}\u{435}\u{43f}\u{443}\u{441}\u{442}\u{43e}\u{439} \u{43c}\u{430}\u{441}\u{441}\u{438}\u{432} \u{43a}\u{43e}\u{440}\u{43e}\u{442}\u{43a}\u{438}\u{445} \u{441}\u{442}\u{440}\u{43e}\u{43a}-\u{448}\u{430}\u{433}\u{43e}\u{432} \u{43f}\u{43e} \u{43f}\u{43e}\u{440}\u{44f}\u{434}\u{43a}\u{443},\n\
         {summary_field_ru}\
         \x20 \"next_tool\": \u{435}\u{434}\u{438}\u{43d}\u{441}\u{442}\u{432}\u{435}\u{43d}\u{43d}\u{44b}\u{439} \u{441}\u{43b}\u{435}\u{434}\u{443}\u{44e}\u{449}\u{438}\u{439} \u{438}\u{43d}\u{441}\u{442}\u{440}\u{443}\u{43c}\u{435}\u{43d}\u{442} \u{2014} \u{43e}\u{434}\u{438}\u{43d} \u{438}\u{437} [{enum_text}],\n\
         \x20 \"task_complete\": \u{431}\u{443}\u{43b}\u{435}\u{432}\u{43e} (true, \u{435}\u{441}\u{43b}\u{438} \u{432}\u{44b}\u{437}\u{43e}\u{432} \u{438}\u{43d}\u{441}\u{442}\u{440}\u{443}\u{43c}\u{435}\u{43d}\u{442}\u{430} \u{43d}\u{435} \u{43d}\u{443}\u{436}\u{435}\u{43d}).\n\
         \u{41d}\u{435} \u{432}\u{44b}\u{437}\u{44b}\u{432}\u{430}\u{439} \u{438}\u{43d}\u{441}\u{442}\u{440}\u{443}\u{43c}\u{435}\u{43d}\u{442}\u{44b} \u{441}\u{435}\u{439}\u{447}\u{430}\u{441}; \u{432}\u{435}\u{440}\u{43d}\u{438} \u{442}\u{43e}\u{43b}\u{44c}\u{43a}\u{43e} json-\u{43e}\u{431}\u{44a}\u{435}\u{43a}\u{442} \u{43f}\u{43b}\u{430}\u{43d}\u{430}."
    )
}

/// Tolerantly parse a prompted-JSON plan object from model text.
///
/// Reuses the `json_utils` parsers: strip `<think>` spans, then take the first
/// balanced top-level json object, falling back to a strict whole-string
/// parse. Returns the raw object (the canonicalisation + schema validation
/// stay in [`DeepStrategy::validated_plan_args`]), or `None` when no json
/// object can be recovered. An error that is not the parser's own output
/// error propagates, as it does in the reference.
pub fn parse_plan_text(text: &str) -> Result<Option<Map<String, Value>>, PortError> {
    if crate::runtime::stale_result_trim::py_strip(text).is_empty() {
        return Ok(None);
    }
    let text = PyStr::from(text);
    let candidates = structured_json_candidates(&text).map_err(parse_error_to_port)?;
    if let Some(first) = candidates.into_iter().next() {
        return Ok(Some(dict_to_map(first)));
    }
    match parse_complete_json(&strip_thinking(&text), DEFAULT_MAX_DEPTH) {
        Ok(dict) => Ok(Some(dict_to_map(dict))),
        Err(error) if error.is_output_parser() => Ok(None),
        Err(error) => Err(parse_error_to_port(error)),
    }
}

fn dict_to_map(dict: crate::json_utils::value::Dict) -> Map<String, Value> {
    match PyValue::Dict(dict).to_serde_lossy() {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn parse_error_to_port(error: ParseError) -> PortError {
    let class = match &error {
        ParseError::Recursion(_) => "builtins.RecursionError",
        _ => "builtins.ValueError",
    };
    PortError::exception(
        [class, "builtins.Exception", "builtins.BaseException"],
        error.message().to_owned(),
    )
}

/// Per-call output cap for the plan step.
///
/// Reuses the loop's existing `llm_output_max_tokens_ratio` budget against the
/// context window, with a 1-token floor so the cap is always positive.
pub fn plan_max_tokens(rc: &LoopConstants, context_max_tokens: Option<i64>) -> i64 {
    let window = context_max_tokens.unwrap_or(rc.model_context_window);
    (((window as f64) * rc.llm_output_max_tokens_ratio).trunc() as i64).max(1)
}

/// One `LLMStreamEvent` as the `ProviderDelta` it becomes
/// (`stream_events_to_provider_deltas`, `runtime/llm/delta_bridge.py:32`), or
/// `None` for the events that yield nothing.
pub type EventToDelta = fn(&LLMStreamEvent) -> Option<ProviderDelta>;

/// Which kind of item the stream opened with (`_normalised_deltas`,
/// `loop_strategies.py:933`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opened {
    /// Nothing read yet.
    Unread,
    /// The first item was a `ProviderDelta`: only deltas pass.
    Deltas,
    /// The first item was an `LLMStreamEvent`: only events pass, bridged.
    Events,
    /// The stream ended (before its first item, or by `aclose`).
    Over,
}

/// `_normalised_deltas` (`loop_strategies.py:933`): the plan stream as
/// `ProviderDelta`s, whichever of the two item kinds the adapter streams.
///
/// The first item decides: a `ProviderDelta` (a streaming provider client)
/// passes through and every later item that is not one is dropped; an
/// `LLMStreamEvent` (the in-memory doubles) is bridged event by event and
/// every later item that is not one is dropped. An empty stream is an empty
/// stream. The reference also logs `deep_strategy: unknown plan-stream item
/// type: %s` and ends for an item of neither kind; `StreamItem` has only the
/// two kinds, so that branch cannot be reached here.
pub struct NormalisedDeltas<'u> {
    upstream: &'u mut dyn PortStream<StreamItem>,
    bridge: EventToDelta,
    opened: Opened,
}

impl<'u> NormalisedDeltas<'u> {
    /// The deltas of `upstream`, events turned into deltas by `bridge`.
    pub fn new(upstream: &'u mut dyn PortStream<StreamItem>, bridge: EventToDelta) -> Self {
        Self {
            upstream,
            bridge,
            opened: Opened::Unread,
        }
    }
}

impl PortStream<ProviderDelta> for NormalisedDeltas<'_> {
    fn next<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, Option<ProviderDelta>> {
        // A `PortFuture` does not borrow the caller's witness, and this one
        // reads the upstream more than once (a dropped item is not an item):
        // it keeps a witness of the same drive.
        let cx = cx.fork();
        crate::ports::native(async move {
            loop {
                if self.opened == Opened::Over {
                    return Ok(None);
                }
                let Some(item) = await_port(&cx, self.upstream.next(&cx)).await? else {
                    self.opened = Opened::Over;
                    return Ok(None);
                };
                if self.opened == Opened::Unread {
                    self.opened = match item.kind() {
                        StreamKind::Delta => Opened::Deltas,
                        StreamKind::Event => Opened::Events,
                    };
                }
                match (self.opened, item) {
                    (Opened::Deltas, StreamItem::Delta(delta)) => return Ok(Some(delta)),
                    (Opened::Events, StreamItem::Event(event)) => {
                        if let Some(delta) = (self.bridge)(&event) {
                            return Ok(Some(delta));
                        }
                    }
                    // An item of the other kind than the stream opened with.
                    _ => {}
                }
            }
        })
    }

    fn aclose<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, ()> {
        let cx = cx.fork();
        crate::ports::native(async move {
            self.opened = Opened::Over;
            await_port(&cx, self.upstream.aclose(&cx)).await
        })
    }

    fn aclose_cut<'a>(
        &'a mut self,
        cx: &CallCx,
        notice: &'a mut crate::contracts::llm::StreamCutNotice,
    ) -> PortFuture<'a, ()> {
        let cx = cx.fork();
        crate::ports::native(async move {
            self.opened = Opened::Over;
            await_port(&cx, self.upstream.aclose_cut(&cx, notice)).await
        })
    }
}

/// Return the loop strategy for `run_mode` - the SINGLE branch point.
///
/// `run_mode` is already validated against `^(direct|deep)$`; `direct` is the
/// safe fallback for any unexpected value so the loop never wedges on an
/// unknown mode.
pub fn select_strategy(run_mode: &str) -> Arc<dyn AgentLoop> {
    if run_mode == "deep" {
        return Arc::new(DeepStrategy);
    }
    Arc::new(DirectStrategy)
}
