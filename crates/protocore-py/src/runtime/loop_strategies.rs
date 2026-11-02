// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The per-turn strategy seam: direct, and the deep mode's planning step.
//!
//! Everything the mature loop already owns — the payload, the dispatch, the
//! pairing, the recovery, the terminal gate — stays shared. A strategy only
//! contributes the step before the action.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};
use serde_json::{Map, Value};

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::contracts::llm::{ProviderDelta, ProviderDeltaKind};
use protocore::contracts::types::{ContentBlock, Message, MessageRole, utc_now};
use protocore::runtime::events::EventType;
use protocore::runtime::loop_strategies as strategies;
use protocore::runtime::query as loop_decisions;

use crate::compat::{json_to_py, py_to_value, read_model, register_submodule};
use crate::contracts::types::message_to_py;
use crate::coroutine::{NativeAsyncGenerator, NativeCoroutine, Shared, emit, shared};
use crate::runtime::context::compaction::messages_from_py;
use crate::runtime::query::{
    aiter_of, as_provider_deltas, cfg, event, iter_with_idle_watchdog, next_item, rc_of,
    rc_snapshot, run_id_of, turn_id_of, usage_int,
};

fn mapping_of(obj: &Bound<'_, PyAny>) -> PyResult<Option<Map<String, Value>>> {
    if obj.is_none() {
        return Ok(None);
    }
    Ok(match py_to_value(obj)? {
        Value::Object(map) => Some(map),
        _ => None,
    })
}

/// The forced planning tool's schema.
#[pyfunction]
#[pyo3(name = "plan_tool_schema")]
fn plan_tool_schema_py(
    py: Python<'_>,
    surface_names: Vec<String>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    json_to_py(
        py,
        &Value::Object(strategies::plan_tool_schema(
            &surface_names,
            include_summary,
        )),
    )
}

/// Validate and canonicalise parsed plan arguments against the schema.
#[pyfunction]
#[pyo3(name = "_validated_plan_args")]
fn validated_plan_args_py(
    py: Python<'_>,
    raw_args: Bound<'_, PyAny>,
    surface_names: Vec<String>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    let read = mapping_of(&raw_args)?;
    match strategies::validated_plan_args(read.as_ref(), &surface_names, include_summary) {
        None => Ok(py.None()),
        Some(canonical) => json_to_py(py, &Value::Object(canonical)),
    }
}

/// The prompted instruction the no-forced-tool fallback asks the plan with.
#[pyfunction]
#[pyo3(name = "_plan_fallback_instruction")]
fn plan_fallback_instruction_py(surface_names: Vec<String>, include_summary: bool) -> String {
    strategies::plan_fallback_instruction(&surface_names, include_summary)
}

/// Recover a plan object from the model's own text.
#[pyfunction]
#[pyo3(name = "_parse_plan_text")]
fn parse_plan_text_py(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    match strategies::parse_plan_text(text, MAX_DATA_NESTING_DEPTH) {
        None => Ok(py.None()),
        Some(parsed) => json_to_py(py, &Value::Object(parsed)),
    }
}

/// The per-call output cap for the planning step.
#[pyfunction]
#[pyo3(name = "_plan_max_tokens_from")]
fn plan_max_tokens_py(window: i64, output_ratio: f64) -> i64 {
    strategies::plan_max_tokens(window, output_ratio)
}

/// The reasoning step one plan produces.
#[pyfunction]
#[pyo3(name = "_reasoning_step_payload_from")]
fn reasoning_step_payload_py(
    py: Python<'_>,
    turn_id: &str,
    plan_args: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let read = mapping_of(&plan_args)?.unwrap_or_default();
    json_to_py(
        py,
        &Value::Object(strategies::reasoning_step_payload(turn_id, &read)),
    )
}

/// The reasoning a recorded planning turn carries, which is never empty.
#[pyfunction]
#[pyo3(name = "_plan_turn_reasoning_from")]
fn plan_turn_reasoning_py(captured: &str, plan_args: Bound<'_, PyAny>) -> PyResult<String> {
    let read = mapping_of(&plan_args)?.unwrap_or_default();
    Ok(strategies::plan_turn_reasoning(captured, &read))
}

/// The strategy a run mode selects.
#[pyfunction]
#[pyo3(name = "_select_strategy_name")]
fn select_strategy_name_py(run_mode: &str) -> &'static str {
    strategies::select_strategy(run_mode)
}

// ---------------------------------------------------------------------------
// the strategies themselves
// ---------------------------------------------------------------------------

/// Adapt the plan schema to the tool declaration a request carries.
///
/// The adapter renders this into the provider's own tool shape; what actually
/// enforces the schema is the forced choice on the request's extras.
fn plan_tool_definition(
    py: Python<'_>,
    surface_names: &[String],
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    let schema = strategies::plan_tool_schema(surface_names, include_summary);
    let function = match schema.get("function") {
        Some(Value::Object(function)) => function.clone(),
        _ => Map::new(),
    };
    let parameters = match function.get("parameters") {
        Some(Value::Object(parameters)) => parameters.clone(),
        _ => Map::new(),
    };
    let types = py.import("protocore.contracts.types")?;
    let schema_kwargs = pyo3::types::PyDict::new(py);
    schema_kwargs.set_item(
        "properties",
        json_to_py(py, parameters.get("properties").unwrap_or(&Value::Null))?,
    )?;
    schema_kwargs.set_item(
        "required",
        json_to_py(py, parameters.get("required").unwrap_or(&Value::Null))?,
    )?;
    // The plan schema freezes its own strictness, so that rides onto the live
    // declaration rather than only the standalone helper: an adapter that can
    // be strict then forbids a field the model invented. Left unset everywhere
    // else, which keeps every other tool as permissive as it was.
    schema_kwargs.set_item(
        "additional_properties",
        json_to_py(
            py,
            parameters
                .get("additionalProperties")
                .unwrap_or(&Value::Null),
        )?,
    )?;
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item(
        "name",
        json_to_py(py, function.get("name").unwrap_or(&Value::Null))?,
    )?;
    kwargs.set_item(
        "description",
        json_to_py(py, function.get("description").unwrap_or(&Value::Null))?,
    )?;
    kwargs.set_item(
        "parameters",
        types
            .getattr("ToolParameterSchema")?
            .call((), Some(&schema_kwargs))?,
    )?;
    Ok(types
        .getattr("ToolDefinition")?
        .call((), Some(&kwargs))?
        .unbind())
}

/// Whether the adapter classified this failure as worth trying elsewhere.
///
/// An adapter attaches a verdict to every failure it raises; a strict
/// forced-tool refusal classifies as one that should fall back. Reading the
/// verdict rather than a provider name is what keeps this free of any
/// knowledge of who is on the other end: an adapter that attaches nothing, or
/// a stall whose verdict says otherwise, simply does not trigger the fallback
/// and the turn degrades as it did before.
fn is_fallback_worthy(exc: &Bound<'_, PyAny>) -> bool {
    exc.getattr("classified")
        .and_then(|verdict| verdict.getattr("should_fallback"))
        .map(|flag| flag.is_truthy().unwrap_or(false))
        .unwrap_or(false)
}

/// Fold one plan call's usage into the run's own and the tree's.
///
/// The same arithmetic the action stream does, so a deep run does not
/// undercount by one call per turn — on the strategy that makes the most of
/// them.
fn record_plan_usage(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    usage: &IndexMap<String, Value>,
) -> PyResult<()> {
    let cache_read = usage_int(
        usage,
        &[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cached_tokens",
        ],
    );
    let cache_creation = usage_int(usage, &["cache_creation_input_tokens"]);
    let input_tokens = usage_int(usage, &["input_tokens"]);
    let output_tokens = usage_int(usage, &["output_tokens"]);
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("input_tokens", input_tokens)?;
    kwargs.set_item("output_tokens", output_tokens)?;
    kwargs.set_item("cache_read_tokens", cache_read)?;
    kwargs.set_item("cache_creation_tokens", cache_creation)?;
    engine
        .getattr("total_usage")?
        .call_method("add", (), Some(&kwargs))?;
    // And against the tree's cumulative ledger, for the same reason this
    // exists at all.
    let ledger = py
        .import("protocore.runtime.run_work_budget")?
        .call_method1(
            "resolve_run_work_ledger",
            (
                engine
                    .getattr("_helpers")
                    .unwrap_or_else(|_| py.None().into_bound(py)),
                engine.getattr("config")?.getattr("rc")?,
            ),
        )?;
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("input_tokens", input_tokens)?;
    kwargs.set_item("output_tokens", output_tokens)?;
    ledger.call_method("charge_tokens", (), Some(&kwargs))?;
    let observer = engine.getattr("config")?.getattr("cache_observer")?;
    if !observer.is_none() {
        let kwargs = pyo3::types::PyDict::new(py);
        kwargs.set_item("tenant_id", engine.getattr("config")?.getattr("tenant_id")?)?;
        kwargs.set_item("cache_read_tokens", cache_read)?;
        kwargs.set_item("prompt_tokens", input_tokens)?;
        kwargs.set_item("cache_breakpoint_count", 0_i64)?;
        observer.call_method("record_run_cache_hit_rate", (), Some(&kwargs))?;
    }
    Ok(())
}

/// The outbound messages a plan call is made with.
///
/// The same wire path the action stream uses, so the plan sees the standing
/// scaffolding and never ships an unanswered call of its own.
fn plan_messages(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
) -> PyResult<Vec<Message>> {
    let rc = rc_snapshot(engine)?;
    let sections: Vec<String> = context.getattr("system_prompt_sections")?.extract()?;
    let messages = messages_from_py(&context.getattr("messages")?)?;
    let mut full = loop_decisions::prepend_system_sections(&sections, &messages);
    full = loop_decisions::repair_outbound_tool_pairing(
        &full,
        &rc.tool_result_pairing_repair_placeholder,
    );
    let (normalized, converted) = loop_decisions::normalize_outbound_system_messages(&full);
    if converted > 0
        && !engine
            .getattr("_outbound_system_normalized_warned")
            .map(|value| value.is_truthy().unwrap_or(false))
            .unwrap_or(false)
    {
        engine.setattr("_outbound_system_normalized_warned", true)?;
        strategy_warn(
            py,
            &format!(
                "normalized {converted} non-leading system message(s) to user role at the plan-call boundary (vLLM-400 guard)"
            ),
        )?;
    }
    Ok(normalized)
}

/// Build the request one plan call is made with.
fn plan_request(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    messages: &[Message],
    tools: Vec<Py<PyAny>>,
    max_tokens: i64,
    extra: Bound<'_, PyDict>,
    call_purpose: &str,
) -> PyResult<Py<PyAny>> {
    let config = engine.getattr("config")?;
    let observability = PyDict::new(py);
    observability.set_item("tenant_id", config.getattr("tenant_id")?)?;
    observability.set_item("run_id", config.getattr("run_id")?)?;
    observability.set_item("parent_run_id", config.getattr("parent_run_id")?)?;
    observability.set_item("session_id", config.getattr("session_id")?)?;
    observability.set_item("agent_id", config.getattr("subagent_id")?)?;
    observability.set_item("call_purpose", call_purpose)?;
    // This is the planning pass, so it says so. It used to say what the action
    // stream says, which is not a member of the category set the routing
    // surface publishes at all — nothing rejected it, and the ledger carried a
    // category no row could ever match. Labelling it correctly does not make it
    // route: this engine holds one provider and builds this request through it,
    // so serving the plan from a different model would mean accepting a second
    // provider per purpose.
    observability.set_item("call_category", "planning")?;
    let outbound = PyList::empty(py);
    for message in messages {
        outbound.append(message_to_py(py, message.clone())?)?;
    }
    let llm = py.import("protocore.contracts.llm")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("model", config.getattr("model_name")?)?;
    kwargs.set_item("messages", outbound)?;
    kwargs.set_item("tools", PyList::new(py, tools.iter().map(|t| t.bind(py)))?)?;
    kwargs.set_item("max_tokens", max_tokens)?;
    kwargs.set_item("extra", extra)?;
    kwargs.set_item(
        "observability",
        llm.getattr("LLMObservabilityContext")?
            .call((), Some(&observability))?,
    )?;
    Ok(llm.getattr("LLMRequest")?.call((), Some(&kwargs))?.unbind())
}

/// Open one plan stream under the shared idle watchdog.
fn plan_stream(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    request: &Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    let rc = rc_snapshot(engine)?;
    let upstream = engine
        .getattr("llm")?
        .call_method1("stream_with_tools", (request.bind(py),))?;
    let deltas = as_provider_deltas(py, upstream)?;
    let watched = iter_with_idle_watchdog(
        py,
        deltas.bind(py).clone(),
        rc.llm_stream_idle_timeout_seconds,
        rc.llm_stream_stall_threshold_seconds,
        Some(rc.llm_stream_reasoning_idle_timeout_seconds),
    )?;
    Ok(aiter_of(watched.bind(py)))
}

/// Say something on the strategy's own logger.
fn strategy_warn(py: Python<'_>, message: &str) -> PyResult<()> {
    let logger = py
        .import("protocore.logging_utils")?
        .call_method1("get_logger", ("protocore.runtime.loop_strategies",))?;
    logger.call_method1("warning", (message,))?;
    Ok(())
}

/// The per-call output cap for the plan step.
fn plan_max_tokens(engine: &Bound<'_, PyAny>, context: &Bound<'_, PyAny>) -> PyResult<i64> {
    let rc = rc_snapshot(engine)?;
    let budgets = context.getattr("budgets")?;
    let window: f64 = if budgets.is_truthy()? {
        budgets.getattr("max_context")?.extract()?
    } else {
        rc.model_context_window as f64
    };
    Ok(strategies::plan_max_tokens(
        window as i64,
        rc.llm_output_max_tokens_ratio,
    ))
}

/// Direct mode — no step before the action.
///
/// The native-thinking axis is threaded onto the request by the shared stream;
/// it is not a strategy's concern.
#[pyclass(
    subclass,
    name = "DirectStrategy",
    module = "protocore.runtime.loop_strategies"
)]
pub(crate) struct DirectStrategy;

#[pymethods]
impl DirectStrategy {
    #[new]
    fn new() -> Self {
        Self
    }

    fn prepare_turn(
        &self,
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        context: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (engine, context);
        let shared = shared();
        let driven = async move { Ok(()) };
        Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
    }
}

/// Deep mode — one forced plan step, then the action.
///
/// The plan is elicited over a plan-only surface with the model's own
/// reasoning on, bounded by the configured effort. Its parsed arguments become
/// exactly one reasoning envelope and a recorded planning turn; the shared loop
/// then drives the real action with the full surface. The plan never dispatches
/// anything itself — it only records intent.
#[pyclass(
    subclass,
    name = "DeepStrategy",
    module = "protocore.runtime.loop_strategies"
)]
pub(crate) struct DeepStrategy;

#[pymethods]
impl DeepStrategy {
    #[new]
    fn new() -> Self {
        Self
    }

    /// Validate and canonicalise parsed plan arguments against the schema.
    #[staticmethod]
    #[pyo3(name = "_validated_plan_args")]
    #[pyo3(signature = (raw_args, surface_names, include_summary))]
    fn validated_plan_args(
        py: Python<'_>,
        raw_args: Bound<'_, PyAny>,
        surface_names: Vec<String>,
        include_summary: bool,
    ) -> PyResult<Py<PyAny>> {
        validated_plan_args_py(py, raw_args, surface_names, include_summary)
    }

    /// Fold the plan call's usage into the run's own and the tree's.
    #[staticmethod]
    #[pyo3(name = "_record_plan_usage")]
    fn record_plan_usage_py(
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        usage: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let read: IndexMap<String, Value> = match py_to_value(&usage)? {
            Value::Object(map) => map.into_iter().collect(),
            _ => IndexMap::new(),
        };
        record_plan_usage(py, &engine, &read)
    }

    /// The reasoning envelope one plan produces.
    #[pyo3(name = "_reasoning_step_payload")]
    fn reasoning_step_payload(
        &self,
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        plan_args: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let turn_id: String = engine.call_method0("turn_id")?.extract()?;
        let read = match py_to_value(&plan_args)? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        json_to_py(
            py,
            &Value::Object(strategies::reasoning_step_payload(&turn_id, &read)),
        )
    }

    /// Record the plan as a paired call and acknowledgement.
    #[pyo3(name = "_append_plan_turn")]
    fn append_plan_turn_py(
        &self,
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        plan_args: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        append_plan_turn(py, &engine, &plan_args)
    }

    /// The non-empty reasoning the recorded planning turn carries.
    #[staticmethod]
    #[pyo3(name = "_plan_turn_reasoning")]
    fn plan_turn_reasoning_of(
        engine: Bound<'_, PyAny>,
        plan_args: Bound<'_, PyAny>,
    ) -> PyResult<String> {
        let captured: String = engine
            .getattr(strategies::DEEP_PLAN_REASONING_ATTR)
            .ok()
            .and_then(|value| value.extract().ok())
            .unwrap_or_default();
        // Consumed and cleared, so a later turn cannot inherit a stale one.
        let _ = engine.delattr(strategies::DEEP_PLAN_REASONING_ATTR);
        let read = match py_to_value(&plan_args)? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        Ok(strategies::plan_turn_reasoning(&captured, &read))
    }

    /// Run the forced plan call and hand back the arguments it decided.
    ///
    /// The one tool the model may call is the plan, and its enumeration of
    /// next tools is the live surface, so a plan can only name something the
    /// turn could actually dispatch. A provider that refuses the strict shape
    /// is answered by the prompted fallback rather than by degrading the turn;
    /// anything else unreadable gives nothing, and the shared loop still acts.
    #[pyo3(name = "_fetch_plan")]
    fn fetch_plan_py(
        &self,
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        context: Bound<'_, PyAny>,
        surface_names: Vec<String>,
    ) -> PyResult<Py<NativeCoroutine>> {
        let held = engine.unbind();
        let context = context.unbind();
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let plan = fetch_plan(&driven_shared, &held, &context, &surface_names).await?;
            Ok(Python::attach(|py| plan.unwrap_or_else(|| py.None())))
        };
        NativeCoroutine::spawn(py, shared, driven)
    }

    /// Ask for the same plan object as prompted JSON, for a provider that
    /// refused the forced tool.
    ///
    /// The rungs are tried most-constrained first and the first one the
    /// provider accepts wins. The model's own reasoning is deliberately not
    /// requested: this path ships only what every provider accepts, and
    /// anything emitted anyway is stripped before the parse.
    #[pyo3(name = "_fetch_plan_fallback")]
    #[pyo3(signature = (engine, full_messages, surface_names, include_summary, *, max_tokens))]
    fn fetch_plan_fallback_py(
        &self,
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        full_messages: Bound<'_, PyAny>,
        surface_names: Vec<String>,
        include_summary: bool,
        max_tokens: i64,
    ) -> PyResult<Py<NativeCoroutine>> {
        let held = engine.unbind();
        let outbound = full_messages.unbind();
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let plan = fetch_plan_fallback(
                &driven_shared,
                &held,
                &outbound,
                &surface_names,
                include_summary,
                max_tokens,
            )
            .await?;
            Ok(Python::attach(|py| plan.unwrap_or_else(|| py.None())))
        };
        NativeCoroutine::spawn(py, shared, driven)
    }

    fn prepare_turn(
        &self,
        py: Python<'_>,
        engine: Bound<'_, PyAny>,
        context: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let held = engine.unbind();
        let context = context.unbind();
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move { prepare_deep_turn(&driven_shared, &held, &context).await };
        Ok(NativeAsyncGenerator::spawn(py, shared, driven)?.into_any())
    }
}

async fn prepare_deep_turn(shared: &Shared, held: &Py<PyAny>, context: &Py<PyAny>) -> PyResult<()> {
    let surface_names: Vec<String> = Python::attach(|py| -> PyResult<Vec<String>> {
        let mut names: Vec<String> = Vec::new();
        for tool in context.bind(py).getattr("tools")?.try_iter()? {
            names.push(tool?.getattr("name")?.extract()?);
        }
        Ok(names)
    })?;
    if surface_names.is_empty() {
        // Nothing to plan over. Skip the step rather than force a choice with
        // no options; the shared loop still runs.
        Python::attach(|py| {
            let engine = held.bind(py);
            strategy_warn(
                py,
                &format!(
                    "DIAG deep_strategy.plan_skipped_empty_surface run={} tenant={}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?
                ),
            )
        })?;
        return Ok(());
    }

    let plan_args = fetch_plan(shared, held, context, &surface_names).await?;
    let Some(plan_args) = plan_args else {
        // The forced call produced nothing readable. Degrade to the shared
        // loop, which still acts, rather than wedging the turn.
        Python::attach(|py| {
            let engine = held.bind(py);
            strategy_warn(
                py,
                &format!(
                    "DIAG deep_strategy.plan_unparsed run={} tenant={}",
                    run_id_of(engine)?,
                    cfg(engine)?.getattr("tenant_id")?.str()?
                ),
            )
        })?;
        return Ok(());
    };

    let envelope = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let engine = held.bind(py);
        let read = match py_to_value(plan_args.bind(py))? {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        event(
            py,
            EventType::ReasoningStep,
            &run_id_of(engine)?,
            strategies::reasoning_step_payload(&turn_id_of(engine)?, &read),
        )
    })?;
    emit(shared, envelope).await?;

    // The plan is recorded so the action turn reads it as context, paired with
    // an acknowledgement so the outbound wire stays valid.
    Python::attach(|py| append_plan_turn(py, held.bind(py), plan_args.bind(py)))
}

/// Run the forced plan call and return what it decided.
async fn fetch_plan(
    shared: &Shared,
    held: &Py<PyAny>,
    context: &Py<PyAny>,
    surface_names: &[String],
) -> PyResult<Option<Py<PyAny>>> {
    let prepared = Python::attach(
        |py| -> PyResult<(Py<PyAny>, Py<PyAny>, bool, i64, Py<PyAny>)> {
            let engine = held.bind(py);
            let context = context.bind(py);
            let include_summary = rc_of(engine)?
                .getattr("agent_deep_plan_include_summary")
                .map(|value| value.is_truthy().unwrap_or(false))
                .unwrap_or(false);
            let plan_tool = plan_tool_definition(py, surface_names, include_summary)?;
            let messages = plan_messages(py, engine, context)?;
            let max_tokens = plan_max_tokens(engine, context)?;
            let extra = PyDict::new(py);
            // The forced choice is what enforces the schema; the model's own
            // reasoning is on, bounded by the configured effort so the plan is not
            // truncated by its own thinking.
            let choice = PyDict::new(py);
            choice.set_item("type", "function")?;
            let function = PyDict::new(py);
            function.set_item("name", strategies::PLAN_TOOL_NAME)?;
            choice.set_item("function", function)?;
            extra.set_item("tool_choice", choice)?;
            extra.set_item("enable_thinking", true)?;
            extra.set_item(
                "reasoning_effort",
                cfg(engine)?.getattr("reasoning_effort")?,
            )?;
            let request = plan_request(
                py,
                engine,
                &messages,
                vec![plan_tool],
                max_tokens,
                extra,
                "deep_plan",
            )?;
            let outbound = PyList::empty(py);
            for message in &messages {
                outbound.append(message_to_py(py, message.clone())?)?;
            }
            let stream = plan_stream(py, engine, &request)?;
            Ok((
                request,
                outbound.into_any().unbind(),
                include_summary,
                max_tokens,
                stream,
            ))
        },
    );
    let (request, outbound, include_summary, max_tokens, iterator) = match prepared {
        Ok(prepared) => prepared,
        Err(err) => return Err(err),
    };
    let _ = request;

    // Only the forced tool's final arguments are accepted. The model is pinned
    // to it and the surface holds nothing else, but a misbehaving provider
    // could still echo another name; letting that stand in for the plan would
    // publish a reasoning envelope for something the model never planned. The
    // call id is tracked so a name that arrives only on the opening delta still
    // matches the delta carrying the arguments.
    let mut plan_call_id: Option<String> = None;
    let mut raw_args: Option<Py<PyAny>> = None;
    // The plan stream's own reasoning is accumulated exactly as the action
    // stream accumulates its own, and threaded to the recorded turn: a provider
    // in thinking mode refuses the ACTION turn when an assistant turn in the
    // context it is handed omits it.
    let mut reasoning_parts: Vec<String> = Vec::new();
    loop {
        let step = next_item(shared, &iterator).await;
        let item = match step {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(err) => {
                let handled = Python::attach(|py| -> PyResult<Option<&'static str>> {
                    let value = err.value(py);
                    if !value
                        .is_instance(&py.import("protocore.contracts.llm")?.getattr("LLMError")?)?
                    {
                        return Ok(None);
                    }
                    let engine = held.bind(py);
                    if is_fallback_worthy(&value) {
                        strategy_warn(
                            py,
                            &format!(
                                "DIAG deep_strategy.plan_forced_rejected_fallback run={} tenant={} error={}",
                                run_id_of(engine)?,
                                cfg(engine)?.getattr("tenant_id")?.str()?,
                                value.get_type().name()?
                            ),
                        )?;
                        return Ok(Some("fallback"));
                    }
                    // Any other stall or failure: degrade to the shared loop,
                    // which still runs and surfaces the SAME failure through
                    // the recovery it already has, rather than wedging the turn
                    // before it starts.
                    strategy_warn(
                        py,
                        &format!(
                            "DIAG deep_strategy.plan_llm_error run={} tenant={} error={}",
                            run_id_of(engine)?,
                            cfg(engine)?.getattr("tenant_id")?.str()?,
                            value.get_type().name()?
                        ),
                    )?;
                    Ok(Some("degrade"))
                })?;
                return match handled {
                    Some("fallback") => {
                        fetch_plan_fallback(
                            shared,
                            held,
                            &outbound,
                            surface_names,
                            include_summary,
                            max_tokens,
                        )
                        .await
                    }
                    Some(_) => Ok(None),
                    None => Err(err),
                };
            }
        };
        let delta: ProviderDelta = Python::attach(|py| read_model(item.bind(py), "ProviderDelta"))?;
        // The plan call's tokens are accounted, so a deep run does not
        // undercount by the call it makes before the action.
        if delta.kind == ProviderDeltaKind::Usage
            && let Some(usage) = &delta.usage
        {
            Python::attach(|py| record_plan_usage(py, held.bind(py), usage))?;
            continue;
        }
        if delta.kind == ProviderDeltaKind::Thinking
            && let Some(content) = &delta.content
            && !content.is_empty()
        {
            reasoning_parts.push(content.clone());
            continue;
        }
        if delta.tool_name.as_deref() == Some(strategies::PLAN_TOOL_NAME)
            && let Some(call_id) = &delta.tool_call_id
        {
            plan_call_id = Some(call_id.clone());
        }
        let is_plan = delta.tool_name.as_deref() == Some(strategies::PLAN_TOOL_NAME)
            || (plan_call_id.is_some() && delta.tool_call_id == plan_call_id);
        if is_plan && let Some(arguments) = &delta.tool_input_final {
            raw_args = Some(Python::attach(|py| {
                json_to_py(py, &Value::Object(arguments.clone().into_iter().collect()))
            })?);
        }
    }
    let validated = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let read = match raw_args.as_ref() {
            Some(args) => match py_to_value(args.bind(py))? {
                Value::Object(map) => Some(map),
                _ => None,
            },
            None => None,
        };
        match strategies::validated_plan_args(read.as_ref(), surface_names, include_summary) {
            None => Ok(py.None()),
            Some(canonical) => json_to_py(py, &Value::Object(canonical)),
        }
    })?;
    if Python::attach(|py| validated.bind(py).is_none()) {
        return Ok(None);
    }
    // The captured reasoning is stashed for the recorded turn — consumed and
    // cleared there — and only when a valid plan will actually be recorded, so
    // the degrade path leaves nothing stale behind.
    Python::attach(|py| {
        held.bind(py).setattr(
            strategies::DEEP_PLAN_REASONING_ATTR,
            reasoning_parts.concat(),
        )
    })?;
    Ok(Some(validated))
}

/// Ask for the plan as prompted JSON when the forced call is refused.
///
/// Used only after a forced call raised a failure the adapter said was worth
/// trying differently. The plan object is described in a synthetic
/// instruction, with no tools and no forced choice. A structured response
/// format is tried first — some providers need the word JSON in the prompt,
/// which the instruction carries — then plain text, stepping down only on a
/// further refusal. Returns nothing if no rung yields a readable, valid plan.
///
/// The model's own reasoning is deliberately not requested here: the degrade
/// path ships only the knobs every provider accepts, and anything the model
/// emits anyway is stripped before the parse.
async fn fetch_plan_fallback(
    shared: &Shared,
    held: &Py<PyAny>,
    outbound: &Py<PyAny>,
    surface_names: &[String],
    include_summary: bool,
    max_tokens: i64,
) -> PyResult<Option<Py<PyAny>>> {
    let formats: Vec<Option<&'static str>> = strategies::PLAN_FALLBACK_RESPONSE_FORMATS.to_vec();
    for response_format in formats {
        let (iterator,) = Python::attach(|py| -> PyResult<(Py<PyAny>,)> {
            let engine = held.bind(py);
            let instruction = strategies::plan_fallback_instruction(surface_names, include_summary);
            let mut messages = messages_from_py(outbound.bind(py))?;
            messages.push(Message {
                role: MessageRole::User,
                content_blocks: vec![ContentBlock::Text {
                    text: instruction,
                    visibility: Default::default(),
                }],
                reasoning_content: None,
                created_at: utc_now(),
                metadata: IndexMap::new(),
            });
            let extra = PyDict::new(py);
            if let Some(kind) = response_format {
                // A plain wire field for an OpenAI-compatible endpoint: an
                // adapter forwards an extra it does not recognise verbatim.
                let format = PyDict::new(py);
                format.set_item("type", kind)?;
                extra.set_item("response_format", format)?;
            }
            let request = plan_request(
                py,
                engine,
                &messages,
                Vec::new(),
                max_tokens,
                extra,
                "deep_plan_fallback",
            )?;
            Ok((plan_stream(py, engine, &request)?,))
        })?;
        let mut text_parts: Vec<String> = Vec::new();
        let mut reasoning_parts: Vec<String> = Vec::new();
        let mut stepped_down = false;
        loop {
            let step = next_item(shared, &iterator).await;
            let item = match step {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(err) => {
                    let verdict = Python::attach(|py| -> PyResult<Option<&'static str>> {
                        let value = err.value(py);
                        if !value.is_instance(
                            &py.import("protocore.contracts.llm")?.getattr("LLMError")?,
                        )? {
                            return Ok(None);
                        }
                        let engine = held.bind(py);
                        if is_fallback_worthy(&value) && response_format.is_some() {
                            // This rung's own format was refused; step down to
                            // the next. A refusal of the plain rung, or a
                            // failure of another kind, stops the ladder.
                            strategy_warn(
                                py,
                                &format!(
                                    "DIAG deep_strategy.plan_fallback_format_rejected run={} tenant={} error={}",
                                    run_id_of(engine)?,
                                    cfg(engine)?.getattr("tenant_id")?.str()?,
                                    value.get_type().name()?
                                ),
                            )?;
                            return Ok(Some("step_down"));
                        }
                        strategy_warn(
                            py,
                            &format!(
                                "DIAG deep_strategy.plan_fallback_llm_error run={} tenant={} error={}",
                                run_id_of(engine)?,
                                cfg(engine)?.getattr("tenant_id")?.str()?,
                                value.get_type().name()?
                            ),
                        )?;
                        Ok(Some("stop"))
                    })?;
                    match verdict {
                        Some("step_down") => {
                            stepped_down = true;
                            break;
                        }
                        Some(_) => return Ok(None),
                        None => return Err(err),
                    }
                }
            };
            let delta: ProviderDelta =
                Python::attach(|py| read_model(item.bind(py), "ProviderDelta"))?;
            if delta.kind == ProviderDeltaKind::Usage
                && let Some(usage) = &delta.usage
            {
                Python::attach(|py| record_plan_usage(py, held.bind(py), usage))?;
                continue;
            }
            if delta.kind == ProviderDeltaKind::Thinking
                && let Some(content) = &delta.content
                && !content.is_empty()
            {
                reasoning_parts.push(content.clone());
                continue;
            }
            if delta.kind == ProviderDeltaKind::Text
                && let Some(content) = &delta.content
                && !content.is_empty()
            {
                text_parts.push(content.clone());
            }
        }
        if stepped_down {
            continue;
        }
        // The provider ACCEPTED this rung, which makes it the authoritative
        // attempt. If its text does not read as a valid plan, the plan is
        // invalid and is refused — exactly as the forced path refuses one —
        // rather than retried on a looser rung that could accept a different,
        // invented plan. Stepping down happens only on a refusal.
        let validated = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let parsed = strategies::parse_plan_text(&text_parts.concat(), MAX_DATA_NESTING_DEPTH);
            match strategies::validated_plan_args(parsed.as_ref(), surface_names, include_summary) {
                None => {
                    let engine = held.bind(py);
                    strategy_warn(
                        py,
                        &format!(
                            "DIAG deep_strategy.plan_fallback_unparsed run={} tenant={} response_format={}",
                            run_id_of(engine)?,
                            cfg(engine)?.getattr("tenant_id")?.str()?,
                            response_format.unwrap_or("plain")
                        ),
                    )?;
                    Ok(py.None())
                }
                Some(canonical) => json_to_py(py, &Value::Object(canonical)),
            }
        })?;
        if Python::attach(|py| validated.bind(py).is_none()) {
            return Ok(None);
        }
        Python::attach(|py| {
            held.bind(py).setattr(
                strategies::DEEP_PLAN_REASONING_ATTR,
                reasoning_parts.concat(),
            )
        })?;
        return Ok(Some(validated));
    }
    Ok(None)
}

/// Record the plan as a paired call and acknowledgement.
///
/// The recorded intent is visible to the action turn and the wire stays valid.
/// The acknowledgement is not an error: the plan tool has no effect outside the
/// run, so this never touches the workspace or the answer.
///
/// The recorded turn ALWAYS carries reasoning, mirroring the action stream. A
/// provider in thinking mode refuses the action turn when an assistant turn in
/// the context it is handed omits it, and a planning turn without any was
/// exactly that. This is not specific to one provider, and one that ignores the
/// field is unaffected.
fn append_plan_turn(
    py: Python<'_>,
    engine: &Bound<'_, PyAny>,
    plan_args: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let read = match py_to_value(plan_args)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let captured: String = engine
        .getattr(strategies::DEEP_PLAN_REASONING_ATTR)
        .ok()
        .and_then(|value| value.extract().ok())
        .unwrap_or_default();
    // Consumed and cleared, so a later turn cannot inherit a stale one.
    let _ = engine.delattr(strategies::DEEP_PLAN_REASONING_ATTR);
    let reasoning = strategies::plan_turn_reasoning(&captured, &read);
    let call_id: String = engine.call_method0("new_tool_call_id")?.extract()?;
    let dumped = PyDict::new(py);
    dumped.set_item("ensure_ascii", false)?;
    let arguments_json: String = py
        .import("json")?
        .call_method("dumps", (plan_args,), Some(&dumped))?
        .extract()?;
    let history = engine.getattr("history")?;
    let planned = Message {
        role: MessageRole::Assistant,
        content_blocks: vec![ContentBlock::ToolUse {
            tool_call_id: call_id.clone(),
            name: strategies::PLAN_TOOL_NAME.to_string(),
            arguments_json,
        }],
        reasoning_content: Some(reasoning),
        created_at: utc_now(),
        metadata: IndexMap::new(),
    };
    history.call_method1("append", (message_to_py(py, planned)?,))?;
    let acknowledged = Message {
        role: MessageRole::Tool,
        content_blocks: vec![ContentBlock::ToolResult {
            tool_call_id: call_id,
            content: strategies::PLAN_RECORDED_RESULT.to_string(),
            is_error: false,
            metadata: IndexMap::new(),
        }],
        reasoning_content: None,
        created_at: utc_now(),
        metadata: IndexMap::new(),
    };
    history.call_method1("append", (message_to_py(py, acknowledged)?,))?;
    Ok(())
}

/// The strategy a run mode selects — the single branch point.
///
/// The mode is already validated where the run is configured; direct is the
/// safe answer for anything unexpected, so the loop never wedges on a mode
/// nobody implements.
#[pyfunction]
fn select_strategy(py: Python<'_>, run_mode: &str) -> PyResult<Py<PyAny>> {
    if strategies::select_strategy(run_mode) == "deep" {
        return Ok(Py::new(py, DeepStrategy)?.into_any());
    }
    Ok(Py::new(py, DirectStrategy)?.into_any())
}

/// The plan tool as the request's own declaration carries it.
#[pyfunction]
#[pyo3(name = "_plan_tool_definition")]
fn plan_tool_definition_py(
    py: Python<'_>,
    surface_names: Vec<String>,
    include_summary: bool,
) -> PyResult<Py<PyAny>> {
    plan_tool_definition(py, &surface_names, include_summary)
}

/// Whether the adapter classified this failure as worth trying differently.
#[pyfunction]
#[pyo3(name = "_is_fallback_worthy")]
fn is_fallback_worthy_py(exc: Bound<'_, PyAny>) -> bool {
    is_fallback_worthy(&exc)
}

/// The per-call output cap for the plan step.
#[pyfunction]
#[pyo3(name = "_plan_max_tokens")]
fn plan_max_tokens_of(engine: Bound<'_, PyAny>, context: Bound<'_, PyAny>) -> PyResult<i64> {
    plan_max_tokens(&engine, &context)
}

/// Read either stream shape as the deltas the loop consumes.
///
/// The same normalisation the turn's own stream does, kept local to the
/// strategy so the two modules do not have to import each other.
#[pyfunction]
#[pyo3(name = "_normalised_deltas")]
fn normalised_deltas_py(py: Python<'_>, upstream: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    as_provider_deltas(py, upstream)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "loop_strategies",
        "protocore._native.runtime.loop_strategies",
    )?;
    m.add("PLAN_TOOL_NAME", strategies::PLAN_TOOL_NAME)?;
    m.add(
        "PLAN_SUMMARY_MAX_LENGTH",
        strategies::PLAN_SUMMARY_MAX_LENGTH,
    )?;
    m.add(
        "_DEEP_PLAN_REASONING_ATTR",
        strategies::DEEP_PLAN_REASONING_ATTR,
    )?;
    m.add("_PLAN_RECORDED_RESULT", strategies::PLAN_RECORDED_RESULT)?;
    let formats = PyTuple::new(
        m.py(),
        strategies::PLAN_FALLBACK_RESPONSE_FORMATS
            .iter()
            .map(|format| match format {
                None => Ok(m.py().None()),
                Some(kind) => {
                    let mapping = pyo3::types::PyDict::new(m.py());
                    mapping.set_item("type", *kind)?;
                    Ok(mapping.into_any().unbind())
                }
            })
            .collect::<PyResult<Vec<Py<PyAny>>>>()?,
    )?;
    m.add("_PLAN_FALLBACK_RESPONSE_FORMATS", formats)?;
    m.add_function(wrap_pyfunction!(plan_tool_schema_py, &m)?)?;
    m.add_function(wrap_pyfunction!(validated_plan_args_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_fallback_instruction_py, &m)?)?;
    m.add_function(wrap_pyfunction!(parse_plan_text_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_max_tokens_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reasoning_step_payload_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_turn_reasoning_py, &m)?)?;
    m.add_function(wrap_pyfunction!(select_strategy_name_py, &m)?)?;
    m.add_class::<DirectStrategy>()?;
    m.add_class::<DeepStrategy>()?;
    m.add_function(wrap_pyfunction!(select_strategy, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_tool_definition_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_fallback_worthy_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plan_max_tokens_of, &m)?)?;
    m.add_function(wrap_pyfunction!(normalised_deltas_py, &m)?)?;
    m.add(
        "_logger",
        m.py()
            .import("protocore.logging_utils")?
            .call_method1("get_logger", ("protocore.runtime.loop_strategies",))?,
    )?;
    Ok(())
}
