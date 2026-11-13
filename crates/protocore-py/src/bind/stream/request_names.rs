// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Names of `protocore.runtime.query` over the crate's request and recovery
//! functions: `build_llm_request(*, ...)` (`query.py:1693`),
//! `run_has_final_answer(engine)` (`:8652`) and
//! `_transient_retry_backoff_seconds(rc, attempt, exc)` (`:8588`).

use std::sync::Arc;

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use protocore::contracts::llm::{CacheBreakpoint, LLMObservabilityContext, LLMRequest};
use protocore::contracts::runtime_constants::SharedLoopConstants;
use protocore::contracts::types::{Message, ToolDefinition};
use protocore::runtime::query::recovery::transient_retry_backoff_seconds;
use protocore::runtime::query::request::{RequestArgs, build_llm_request as build};

use crate::compat::convert::{FromHost, ToHost, model_from_host};
use crate::engine::core::QueryEngineCore;
use crate::surface::namespace;
use crate::types::contracts::llm::llm_request_from_native;
use crate::types::contracts::types::shared_message;

const QUERY: &str = "protocore.runtime.query";

fn listed<T>(
    items: &Bound<'_, PyAny>,
    each: impl Fn(&Bound<'_, PyAny>) -> PyResult<T>,
) -> PyResult<Vec<T>> {
    items.try_iter()?.map(|item| each(&item?)).collect()
}

/// `build_llm_request(*, model, messages, max_tokens, ...)`.
#[pyfunction]
#[pyo3(signature = (
    *,
    model,
    messages,
    max_tokens,
    tools = None,
    temperature = None,
    thinking_enabled = None,
    reasoning_effort = None,
    forced_tool_choice = None,
    tool_choice_required = false,
    response_format = None,
    cache_breakpoints = None,
    volatile_suffix_messages = 0,
    observability = None,
))]
#[allow(clippy::too_many_arguments)]
fn build_llm_request(
    py: Python<'_>,
    model: String,
    messages: &Bound<'_, PyAny>,
    max_tokens: i64,
    tools: Option<&Bound<'_, PyAny>>,
    temperature: Option<f64>,
    thinking_enabled: Option<bool>,
    reasoning_effort: Option<String>,
    forced_tool_choice: Option<String>,
    tool_choice_required: bool,
    response_format: Option<&Bound<'_, PyAny>>,
    cache_breakpoints: Option<&Bound<'_, PyAny>>,
    volatile_suffix_messages: i64,
    observability: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    // `list(messages)`, `list(tools)`: the caller's own objects, read once.
    let given_messages = messages.try_iter()?.collect::<PyResult<Vec<_>>>()?;
    let given_tools = match tools {
        Some(tools) => tools.try_iter()?.collect::<PyResult<Vec<_>>>()?,
        None => Vec::new(),
    };
    // A native message is read as the allocation it holds, so the request
    // shares the caller's messages and none of them is dumped and parsed.
    let shared: Option<Vec<Arc<Message>>> = given_messages.iter().map(shared_message).collect();
    let native = shared.is_some();
    let messages = match shared {
        Some(messages) => messages,
        None => given_messages
            .iter()
            .map(|m| Message::from_host(m).map(Arc::new))
            .collect::<PyResult<Vec<_>>>()?,
    };
    let tools = given_tools
        .iter()
        .map(ToolDefinition::from_host)
        .collect::<PyResult<Vec<_>>>()?;
    let response_format = match response_format {
        Some(format) if !format.is_none() => Some(
            pythonize::depythonize::<serde_json::Map<String, serde_json::Value>>(format)
                .map_err(|e| PyTypeError::new_err(e.to_string()))?,
        ),
        _ => None,
    };
    let given_breakpoints = cache_breakpoints.filter(|points| !points.is_none());
    let cache_breakpoints = match given_breakpoints {
        Some(points) => Some(listed(points, |p| {
            model_from_host::<CacheBreakpoint>(p, "protocore.contracts.llm.CacheBreakpoint")
        })?),
        None => None,
    };
    let given_observability = observability.filter(|context| !context.is_none());
    let observability = match given_observability {
        Some(context) => Some(model_from_host::<LLMObservabilityContext>(
            context,
            "protocore.contracts.llm.LLMObservabilityContext",
        )?),
        None => None,
    };
    let request: LLMRequest = build(RequestArgs {
        model,
        messages,
        max_tokens,
        tools,
        temperature,
        thinking_enabled,
        reasoning_effort,
        forced_tool_choice,
        tool_choice_required,
        response_format,
        cache_breakpoints,
        volatile_suffix_messages,
        observability,
    })
    .map_err(|e| PyValueError::new_err(e.to_string()))?;
    if !native {
        // A message that is not a native one (a mapping, another class) is
        // read as the model reads it, and the request is made of the value.
        return request.to_host(py);
    }
    // `LLMRequest(model=..., messages=list(messages), tools=list(tools),
    // max_tokens=..., temperature=..., extra=extra, observability=...)`
    // (`query.py:1768-1776`): the keywords of that call, over the value
    // already built from the same objects.
    let extra = pythonize::pythonize(py, &request.extra)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    if let Some(points) = given_breakpoints {
        // `extra["cache_breakpoints"] = cache_breakpoints`: the caller's.
        extra.set_item("cache_breakpoints", points)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("model", &request.model)?;
    kwargs.set_item("messages", PyList::new(py, &given_messages)?)?;
    kwargs.set_item("tools", PyList::new(py, &given_tools)?)?;
    kwargs.set_item("max_tokens", request.max_tokens)?;
    kwargs.set_item("temperature", request.temperature)?;
    kwargs.set_item("extra", extra)?;
    kwargs.set_item("observability", given_observability)?;
    llm_request_from_native(py, request, &kwargs)
}

/// `run_has_final_answer(engine)`.
#[pyfunction]
fn run_has_final_answer(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let core = engine
        .cast::<QueryEngineCore>()
        .map_err(|_| PyTypeError::new_err("run_has_final_answer expects the native QueryEngine"))?;
    Ok(core
        .get()
        .engine("run_has_final_answer")?
        .has_final_answer())
}

/// `_step_reasoning_after_cut(engine, round_)`: the next bounded control
/// change after a reasoning-only cut, `None` when no step is left.
#[pyfunction]
fn _step_reasoning_after_cut(engine: &Bound<'_, PyAny>, round_: i64) -> PyResult<Option<String>> {
    let core = engine.cast::<QueryEngineCore>().map_err(|_| {
        PyTypeError::new_err("_step_reasoning_after_cut expects the native QueryEngine")
    })?;
    let native = core.get().engine("_step_reasoning_after_cut")?;
    Ok(protocore::runtime::query::recovery::step_reasoning(
        native, round_,
    ))
}

/// `_transient_retry_backoff_seconds(rc, attempt, exc)`.
#[pyfunction]
fn _transient_retry_backoff_seconds(
    py: Python<'_>,
    rc: &Bound<'_, PyAny>,
    attempt: i64,
    exc: &Bound<'_, PyAny>,
) -> PyResult<f64> {
    let rc = SharedLoopConstants::from_host(rc)?;
    let exc = crate::rt::host_error::port_error_from_py(py, PyErr::from_value(exc.clone()));
    Ok(transient_retry_backoff_seconds(&rc, attempt, &exc))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, QUERY)?;
    ns.add_function(wrap_pyfunction!(build_llm_request, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_has_final_answer, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_transient_retry_backoff_seconds, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_step_reasoning_after_cut, &ns)?)?;
    Ok(())
}
