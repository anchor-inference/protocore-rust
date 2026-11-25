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
    // `LLMRequest(messages=[...])` validates a mapping into a `Message`, as
    // pydantic does: the request holds that message, not the mapping.
    let given_messages = given_messages
        .into_iter()
        .map(|item| {
            if item.cast::<pyo3::types::PyMapping>().is_ok() {
                crate::compat::convert::facade_class(py, "protocore.contracts.types.Message")?
                    .call_method1("model_validate", (item,))
            } else {
                Ok(item)
            }
        })
        .collect::<PyResult<Vec<_>>>()?;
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
            crate::types::pydantic::depythonize::<serde_json::Map<String, serde_json::Value>>(
                format,
            )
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
        // A message that is not a native one (another class) is read as the
        // model reads it, and the request is made of the value; the cache
        // breakpoints in its `extra` are still the caller's object.
        let made = request.to_host(py)?;
        if let Some(points) = given_breakpoints {
            made.bind(py)
                .getattr("extra")?
                .set_item("cache_breakpoints", points)?;
        }
        return Ok(made);
    }
    // `LLMRequest(model=..., messages=list(messages), tools=list(tools),
    // max_tokens=..., temperature=..., extra=extra, observability=...)`
    // (`query.py:1768-1776`): the keywords of that call, over the value
    // already built from the same objects.
    let extra = crate::types::pydantic::to_py(py, &request.extra)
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

/// The crate engine behind the native engine object `engine`, for `what`.
fn native(
    engine: &Bound<'_, PyAny>,
    what: &str,
) -> PyResult<protocore::runtime::query_engine::QueryEngine> {
    let core = engine
        .cast::<QueryEngineCore>()
        .map_err(|_| PyTypeError::new_err(format!("{what} expects the native QueryEngine")))?;
    Ok(core.get().engine(what)?.clone())
}

/// `_apply_context_overflow_retry_output_cap(engine, max_output_tokens)`.
#[pyfunction]
fn _apply_context_overflow_retry_output_cap(
    engine: &Bound<'_, PyAny>,
    max_output_tokens: i64,
) -> PyResult<i64> {
    let native = native(engine, "_apply_context_overflow_retry_output_cap")?;
    Ok(
        protocore::runtime::query::stream::apply_context_overflow_retry_output_cap(
            &native,
            max_output_tokens,
        ),
    )
}

/// `_transient_retry_permitted(engine)`.
#[pyfunction]
fn _transient_retry_permitted(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native(engine, "_transient_retry_permitted")?;
    Ok(protocore::runtime::query::recovery::transient_retry_permitted_now(&native))
}

/// The body of `_await_transient_retry_backoff`: the crate's wait, in the
/// awaiting task.
struct BackoffBody {
    engine: protocore::runtime::query_engine::QueryEngine,
    seconds: f64,
}

impl crate::rt::drive::TurnBody for BackoffBody {
    fn events(&self) -> crate::rt::drive::EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(
        self: Box<Self>,
        _drive: crate::rt::drive::Drive,
    ) -> futures::future::BoxFuture<'static, crate::rt::drive::DriveResult> {
        let BackoffBody { engine, seconds } = *self;
        Box::pin(async move {
            protocore::runtime::query::recovery::transient_retry_backoff_wait(&engine, seconds)
                .await;
            Ok(None)
        })
    }
}

/// `async _await_transient_retry_backoff(engine, seconds)`.
#[pyfunction]
fn _await_transient_retry_backoff(engine: &Bound<'_, PyAny>, seconds: f64) -> PyResult<Py<PyAny>> {
    let native = native(engine, "_await_transient_retry_backoff")?;
    Ok(crate::rt::host_awaitable::host_awaitable(
        engine.py(),
        Box::new(BackoffBody {
            engine: native,
            seconds,
        }),
    )?
    .into_any())
}

/// `_prepend_system_sections(sections, messages)` (`query.py:12997`): one
/// system message of the non-empty sections joined by a blank line, then
/// the messages themselves (the same objects).
#[pyfunction]
fn _prepend_system_sections<'py>(
    sections: &Bound<'py, PyAny>,
    messages: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, pyo3::types::PyList>> {
    let py = sections.py();
    let messages: Vec<Bound<'py, PyAny>> = messages.try_iter()?.collect::<PyResult<_>>()?;
    if !sections.is_truthy()? {
        return pyo3::types::PyList::new(py, messages);
    }
    let mut body: Vec<Bound<'py, PyAny>> = Vec::new();
    for section in sections.try_iter()? {
        let section = section?;
        if section.is_truthy()? {
            body.push(section);
        }
    }
    let body = pyo3::types::PyString::new(py, "\n\n").call_method1("join", (body,))?;
    if !body.is_truthy()? {
        return pyo3::types::PyList::new(py, messages);
    }
    let types = py.import("protocore.contracts.types")?;
    let text = pyo3::types::PyDict::new(py);
    text.set_item("text", body)?;
    let block = types.getattr("TextBlock")?.call((), Some(&text))?;
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("role", types.getattr("MessageRole")?.getattr("system")?)?;
    kwargs.set_item("content_blocks", vec![block])?;
    let system = types.getattr("Message")?.call((), Some(&kwargs))?;
    let mut out = Vec::with_capacity(messages.len() + 1);
    out.push(system);
    out.extend(messages);
    pyo3::types::PyList::new(py, out)
}

/// `_normalize_outbound_system_messages(messages)` (`query.py:13163`): every
/// `system` message past index 0 as a `user`-role copy (content and
/// metadata kept), the others the same objects; and how many were turned.
#[pyfunction]
fn _normalize_outbound_system_messages<'py>(
    messages: &Bound<'py, PyAny>,
) -> PyResult<(Bound<'py, pyo3::types::PyList>, usize)> {
    let py = messages.py();
    let role = py
        .import("protocore.contracts.types")?
        .getattr("MessageRole")?;
    let system = role.getattr("system")?;
    let update = pyo3::types::PyDict::new(py);
    update.set_item("role", role.getattr("user")?)?;
    let kwargs = pyo3::types::PyDict::new(py);
    kwargs.set_item("update", update)?;
    let mut converted = 0;
    let mut out = Vec::new();
    for (index, message) in messages.try_iter()?.enumerate() {
        let message = message?;
        if index != 0 && message.getattr("role")?.is(&system) {
            out.push(message.call_method("model_copy", (), Some(&kwargs))?);
            converted += 1;
        } else {
            out.push(message);
        }
    }
    Ok((pyo3::types::PyList::new(py, out)?, converted))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, QUERY)?;
    ns.add_function(wrap_pyfunction!(_prepend_system_sections, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_normalize_outbound_system_messages, &ns)?)?;
    ns.add_function(wrap_pyfunction!(
        _apply_context_overflow_retry_output_cap,
        &ns
    )?)?;
    ns.add_function(wrap_pyfunction!(_transient_retry_permitted, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_await_transient_retry_backoff, &ns)?)?;
    ns.add_function(wrap_pyfunction!(build_llm_request, &ns)?)?;
    ns.add_function(wrap_pyfunction!(run_has_final_answer, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_transient_retry_backoff_seconds, &ns)?)?;
    ns.add_function(wrap_pyfunction!(_step_reasoning_after_cut, &ns)?)?;
    Ok(())
}
