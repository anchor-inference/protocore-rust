// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The private names of `protocore.runtime.tool_dispatch` a host can reach:
//! the normalisation patterns, the argument errors, the logger and the
//! helpers the dispatch is made of.
//!
//! The patterns are the crate's own (`MODULE_PATTERNS`, the text the
//! dispatch compiles), handed out as `re.compile` of that text. A helper
//! whose answer is the crate's decision (the cancel race, the soft-cap
//! count, the constants' fallbacks, the hallucination hint, the line of an
//! unseen tool, an event's annotation) calls the crate's function. A helper
//! that only reads or copies the host's objects (a context's attributes, a
//! metadata bag, the dict a replay is recorded in) does it on those objects
//! with the crate's keys, so what the host put in a bag stays the object it
//! put there, as in the reference.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::exec::timeout::Timed;
use protocore::ports::drive::CallCx;
use protocore::runtime::query::dispatch::soft_cap;
use protocore::runtime::tool_dispatch::{
    self as core, DispatchConstants, MODULE_PATTERNS, RawDispatchConstants,
};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PySet, PyString, PyTuple};
use serde_json::{Map, Value};

use super::dispatcher::{constants_of, failure_of, nesting_exceeds_by, tool_context_of, unbuilt};
use crate::bind::contracts_core::run_state::{PyRunScopedState, native_handle, push_native_writes};
use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::compat::convert::{FromHost, ToHost, model_to_host};
use crate::rt::drive::{Drive, DriveResult, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::rt::py_clock::PyLoopTimer;

const MODULE: &str = "protocore.runtime.tool_dispatch";

// --- what the module binds at import -----------------------------------------------------------

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        _ => None,
    })
}

/// `re.compile(pattern)` of each of the crate's patterns, flags and all.
fn add_patterns(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = ns.py();
    let re = py.import("re")?;
    let ignore_case = re.getattr("IGNORECASE")?;
    for pattern in MODULE_PATTERNS {
        let compiled = if pattern.ignore_case {
            re.call_method1("compile", (pattern.pattern, &ignore_case))?
        } else {
            re.call_method1("compile", (pattern.pattern,))?
        };
        ns.add(pattern.name, compiled)?;
    }
    Ok(())
}

// --- the run's constants and state, read off the context -------------------------------------

/// `_run_constants(ctx)`: `ctx.run_state.rc`, or `None` without a state.
#[pyfunction]
fn _run_constants<'py>(ctx: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let state = ctx.getattr("run_state")?;
    if state.is_none() {
        return Ok(state);
    }
    state.getattr("rc")
}

/// `getattr(_run_constants(ctx), name, None)`.
fn constant<'py>(ctx: &Bound<'py, PyAny>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    let py = ctx.py();
    let rc = _run_constants(ctx)?;
    match rc.getattr(name) {
        Ok(value) => Ok(value),
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            Ok(py.None().into_bound(py))
        }
        Err(e) => Err(e),
    }
}

/// `_resolve_max_data_nesting_depth(ctx)`: the run's positive int, the
/// crate's fallback otherwise.
#[pyfunction]
fn _resolve_max_data_nesting_depth<'py>(ctx: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = ctx.py();
    let raw = constant(ctx, "max_data_nesting_depth")?;
    let given = if is_int_not_bool(&raw) {
        match raw.extract::<i64>() {
            Ok(value) => Some(value),
            // An int past i64 is positive or negative, and only a positive
            // one is the depth.
            Err(_) => {
                if raw.gt(0)? {
                    return Ok(raw);
                }
                Some(0)
            }
        }
    } else {
        None
    };
    let resolved = DispatchConstants::resolve(RawDispatchConstants {
        max_data_nesting_depth: given,
        ..RawDispatchConstants::default()
    });
    Ok(resolved
        .max_data_nesting_depth
        .into_pyobject(py)?
        .into_any())
}

fn is_int_not_bool(value: &Bound<'_, PyAny>) -> bool {
    value.is_instance_of::<PyInt>() && !value.is_instance_of::<PyBool>()
}

/// `_tool_cancel_drain_seconds(ctx)`: the run's positive `int` / `float`,
/// the crate's fallback otherwise.
#[pyfunction]
fn _tool_cancel_drain_seconds(ctx: &Bound<'_, PyAny>) -> PyResult<f64> {
    let raw = constant(ctx, "tool_cancel_drain_seconds")?;
    let given = if is_int_not_bool(&raw) || raw.is_instance_of::<PyFloat>() {
        // `float(drain)`: an int too large for a float is the interpreter's
        // `OverflowError`.
        Some(
            ctx.py()
                .get_type::<PyFloat>()
                .call1((&raw,))?
                .extract::<f64>()?,
        )
    } else {
        None
    };
    Ok(DispatchConstants::resolve(RawDispatchConstants {
        tool_cancel_drain_seconds: given,
        ..RawDispatchConstants::default()
    })
    .tool_cancel_drain_seconds)
}

/// `_run_cancel_event(ctx)`: `ctx.run_state.cancel_event`, or `None`.
#[pyfunction]
fn _run_cancel_event<'py>(ctx: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let state = ctx.getattr("run_state")?;
    if state.is_none() {
        return Ok(state);
    }
    state.getattr("cancel_event")
}

/// `_admission_deferred(ctx)`: the evidence context's own flag, `False`
/// without one.
#[pyfunction]
fn _admission_deferred<'py>(ctx: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let evidence = ctx.getattr("evidence")?;
    if evidence.is_none() {
        return Ok(PyBool::new(ctx.py(), false).to_owned().into_any());
    }
    evidence.getattr("admission_deferred")
}

// --- values -----------------------------------------------------------------------------------

/// `_coerce_non_negative_int(value)`: `int(value)` unless it is a bool,
/// refused by `int()` or negative.
#[pyfunction]
fn _coerce_non_negative_int<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = value.py();
    if value.is_instance_of::<PyBool>() {
        return Ok(None);
    }
    let coerced = match py.get_type::<PyInt>().call1((value,)) {
        Ok(coerced) => coerced,
        Err(e) if e.is_instance_of::<PyTypeError>(py) || e.is_instance_of::<PyValueError>(py) => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if coerced.lt(0)? {
        return Ok(None);
    }
    Ok(Some(coerced))
}

/// `_resolve_tool_timeout_seconds(tool, *, flat_timeout_seconds)`.
#[pyfunction]
#[pyo3(signature = (tool, *, flat_timeout_seconds))]
fn _resolve_tool_timeout_seconds<'py>(
    tool: &Bound<'py, PyAny>,
    flat_timeout_seconds: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = tool.py();
    let flat = || py.get_type::<PyFloat>().call1((flat_timeout_seconds,));
    let defers = optional_attr(tool, "should_defer")?;
    if !defers.is_some_and(|d| d.is(PyBool::new(py, true))) {
        return flat();
    }
    let declared = match optional_attr(tool, "default_timeout_ms")? {
        Some(declared) => _coerce_non_negative_int(&declared)?,
        None => None,
    };
    match declared {
        Some(ms) if ms.is_truthy()? => ms.div(1000.0),
        _ => flat(),
    }
}

/// `getattr(obj, name, None)`, `None` as `None`.
fn optional_attr<'py>(obj: &Bound<'py, PyAny>, name: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    match obj.getattr(name) {
        Ok(value) if value.is_none() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(obj.py()) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `_metadata_flag(metadata, key, *, default)`: only a real `bool` under
/// `key` overrides `default`.
#[pyfunction]
#[pyo3(signature = (metadata, key, *, default))]
fn _metadata_flag<'py>(
    metadata: &Bound<'py, PyAny>,
    key: &Bound<'py, PyAny>,
    default: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    if !metadata.is_truthy()? {
        return Ok(default);
    }
    let value = metadata.call_method1("get", (key, &default))?;
    if value.is_instance_of::<PyBool>() {
        return Ok(value);
    }
    Ok(default)
}

/// `_nesting_exceeds(value, max_depth)`.
#[pyfunction]
fn _nesting_exceeds(value: &Bound<'_, PyAny>, max_depth: &Bound<'_, PyAny>) -> PyResult<bool> {
    match max_depth.extract::<i64>() {
        Ok(limit) if !max_depth.is_instance_of::<PyFloat>() => {
            nesting_exceeds_by(value, |depth| Ok(depth >= limit))
        }
        // A float or any other object is compared as the interpreter
        // compares `depth >= max_depth`.
        _ => nesting_exceeds_by(value, |depth| {
            depth.into_pyobject(value.py())?.ge(max_depth)
        }),
    }
}

/// `_declared_allowlist(subagent_whitelist)`: `None` or empty admits all.
#[pyfunction]
fn _declared_allowlist<'py>(
    subagent_whitelist: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyFrozenSet>>> {
    if subagent_whitelist.is_none() {
        return Ok(None);
    }
    let allow = subagent_whitelist
        .py()
        .get_type::<PyFrozenSet>()
        .call1((subagent_whitelist,))?
        .cast_into::<PyFrozenSet>()?;
    Ok((!allow.is_empty()).then_some(allow))
}

/// `_contract_hallucination_hint(tool_name, *, finalize_terminal=False)`:
/// the crate's text.
#[pyfunction]
#[pyo3(signature = (tool_name, *, finalize_terminal=None))]
fn _contract_hallucination_hint(
    tool_name: &Bound<'_, PyAny>,
    finalize_terminal: Option<&Bound<'_, PyAny>>,
) -> PyResult<String> {
    let finalize = match finalize_terminal {
        Some(flag) => flag.is_truthy()?,
        None => false,
    };
    // `tool_name == "finalization_contract"` holds only for text; any other
    // value is written with `format()`.
    let (name, is_text) = match tool_name.cast::<PyString>() {
        Ok(text) => (text.to_str()?.to_owned(), true),
        Err(_) => (tool_name.str()?.to_string(), false),
    };
    Ok(core::contract_hallucination_hint(
        &name,
        finalize && is_text,
    ))
}

/// `_dispatch_replay_metadata(kind, message, extra=None)`: a copy of
/// `extra` with the failure's kind and message under the crate's keys.
#[pyfunction]
#[pyo3(signature = (kind, message, extra=None))]
fn _dispatch_replay_metadata<'py>(
    kind: &Bound<'py, PyAny>,
    message: &Bound<'py, PyAny>,
    extra: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyDict>> {
    let metadata = copied_dict(kind.py(), extra)?;
    metadata.set_item(
        core::DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY,
        kind.getattr("value")?,
    )?;
    metadata.set_item(core::DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY, message)?;
    Ok(metadata)
}

/// `dict(value or {})`.
fn copied_dict<'py>(
    py: Python<'py>,
    value: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyDict>> {
    match value {
        Some(value) if value.is_truthy()? => py
            .get_type::<PyDict>()
            .call1((value,))?
            .cast_into::<PyDict>()
            .map_err(Into::into),
        _ => Ok(PyDict::new(py)),
    }
}

// --- the soft cap -----------------------------------------------------------------------------

/// `_append_soft_cap_warning_to_content(content, warning)`: the crate's
/// annotation of the text.
#[pyfunction]
fn _append_soft_cap_warning_to_content<'py>(
    content: Bound<'py, PyAny>,
    warning: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = content.py();
    // `str(warning.get("message") or "")`.
    let message = warning.call_method1("get", ("message",))?;
    let message = if message.is_truthy()? {
        message.str()?.to_string()
    } else {
        String::new()
    };
    let mut given = Map::new();
    given.insert("message".into(), Value::String(message));
    // The crate's tail of an empty content: nothing when the message is
    // blank, and the content stays the object it was.
    let tail = soft_cap::append_soft_cap_warning_to_content("", &given);
    if tail.is_empty() {
        return Ok(content);
    }
    let annotated = match content.cast::<PyString>() {
        Ok(text) => soft_cap::append_soft_cap_warning_to_content(text.to_str()?, &given),
        // `f"{content}{separator}..."` of a value that is not text, the
        // separator by its truthiness.
        Err(_) => {
            let separator = if content.is_truthy()? { "\n\n" } else { "" };
            format!("{}{separator}{tail}", content.str()?)
        }
    };
    Ok(PyString::new(py, &annotated).into_any())
}

/// `_merge_soft_cap_warning_metadata(metadata, warning)`: a copy of the bag
/// with the warning under the crate's two keys, one `dict(warning)` in both.
#[pyfunction]
fn _merge_soft_cap_warning_metadata<'py>(
    metadata: &Bound<'py, PyAny>,
    warning: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let py = warning.py();
    let merged = copied_dict(py, Some(metadata))?;
    let warning = py.get_type::<PyDict>().call1((warning,))?;
    merged.set_item(core::TOOL_CALL_SOFT_CAP_METADATA_KEY, &warning)?;
    let warnings = match merged.get_item(core::TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY)? {
        Some(raw) if raw.is_instance_of::<PyList>() => {
            let all = PyList::empty(py);
            for item in raw.try_iter()? {
                all.append(item?)?;
            }
            all.append(&warning)?;
            all
        }
        _ => PyList::new(py, [&warning])?,
    };
    merged.set_item(core::TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY, warnings)?;
    Ok(merged)
}

/// `_annotate_tool_result_event(event, *, warning, content, metadata)`: the
/// crate's annotation of a `tool_result` event; any other event as it is.
#[pyfunction]
#[pyo3(signature = (event, *, warning, content, metadata))]
fn _annotate_tool_result_event<'py>(
    event: Bound<'py, PyAny>,
    warning: &Bound<'py, PyAny>,
    content: &str,
    metadata: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = event.py();
    let tool_result =
        facade_attr(py, "protocore.runtime.events.types", "EventType")?.getattr("TOOL_RESULT")?;
    if !event.getattr("type")?.is(&tool_result) {
        return Ok(event);
    }
    let native = crate::rt::callable::turn_event_from_py(&event)?;
    let warning = Map::<String, Value>::from_host(warning)?;
    let metadata = Map::<String, Value>::from_host(metadata)?;
    let annotated = soft_cap::annotate_tool_result_event(native, &warning, content, &metadata);
    Ok(crate::bind::leaves::events::turn_event_to_py(py, annotated)?.into_bound(py))
}

/// `await _record_tool_call_soft_cap_warning(ctx=ctx, tool_name=...)`: the
/// crate counts the call on the run's state and answers the warning.
#[pyfunction]
#[pyo3(signature = (*, ctx, tool_name))]
fn _record_tool_call_soft_cap_warning(
    ctx: &Bound<'_, PyAny>,
    tool_name: String,
) -> PyResult<Py<NativeCoroutine>> {
    let py = ctx.py();
    let state = ctx.getattr("run_state")?;
    let state = if state.is_none() {
        None
    } else {
        match state.cast_into::<PyRunScopedState>() {
            Ok(native) => Some(native.unbind()),
            Err(_) => {
                return Err(unbuilt(
                    "_record_tool_call_soft_cap_warning of a run_state that is not the native \
                     RunScopedState",
                ));
            }
        }
    };
    NativeCoroutine::new(
        py,
        "_record_tool_call_soft_cap_warning",
        Ready::new(move |py| {
            let Some(state) = state else {
                return Ok(py.None());
            };
            let state = state.bind(py);
            let handle = native_handle(state)?;
            let warning = soft_cap::record_tool_call_soft_cap_warning(&handle, &tool_name);
            push_native_writes(state, &handle)?;
            match warning {
                Some(warning) => warning.to_host(py),
                None => Ok(py.None()),
            }
        }),
    )
}

// --- the unseen tool's line -------------------------------------------------------------------

/// `_unseen_tool_signature(ctx, tool, policy, allowlist)`: the crate's text
/// over the tool's line, when the model was told the tools it saw and this
/// one, admitted, was not among them.
#[pyfunction]
fn _unseen_tool_signature(
    ctx: &Bound<'_, PyAny>,
    tool: &Bound<'_, PyAny>,
    policy: &Bound<'_, PyAny>,
    allowlist: &Bound<'_, PyAny>,
) -> PyResult<String> {
    let py = ctx.py();
    let advertised = facade_attr(py, "protocore.contracts.tools", "read_metadata")?
        .call1((ctx, core::ADVERTISED_TOOLS_METADATA_KEY))?;
    let listed = advertised.is_instance_of::<PyFrozenSet>()
        || advertised.is_instance_of::<PySet>()
        || advertised.is_instance_of::<PyTuple>()
        || advertised.is_instance_of::<PyList>();
    let name = tool.getattr("name")?;
    if !listed || advertised.contains(&name)? {
        return Ok(String::new());
    }
    let admitted = facade_attr(py, "protocore.contracts.tool_registry", "policy_admits")?
        .call1((policy, &name))?
        .is_truthy()?;
    if !admitted || (!allowlist.is_none() && !allowlist.contains(&name)?) {
        return Ok(String::new());
    }
    let line = facade_attr(py, "protocore.runtime.tool_retrieval", "tool_line")?
        .call1((tool.getattr("definition")?,))?;
    Ok(core::unseen_tool_text(&line.str()?.to_string()))
}

// --- the cancel race --------------------------------------------------------------------------

/// `await _invoke_tool_raced_with_cancel(*, tool, ctx, final_args,
/// effective_timeout, cancel_event)`: the crate's race of the timed call
/// against the event, on the host's loop.
#[pyfunction]
#[pyo3(signature = (*, tool, ctx, final_args, effective_timeout, cancel_event))]
fn _invoke_tool_raced_with_cancel(
    tool: &Bound<'_, PyAny>,
    ctx: &Bound<'_, PyAny>,
    final_args: &Bound<'_, PyAny>,
    effective_timeout: f64,
    cancel_event: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let py = tool.py();
    // The crate's clock takes a finite budget; `inf` and `nan` are refused
    // here rather than handed to a timer that cannot hold them.
    if !effective_timeout.is_finite() {
        return Err(PyValueError::new_err(format!(
            "effective_timeout must be a finite number of seconds, got {effective_timeout}"
        )));
    }
    let body = Raced {
        tool: tool.clone().unbind(),
        ctx: ctx.clone().unbind(),
        final_args: final_args.clone().unbind(),
        effective_timeout,
        cancel_event: cancel_event.clone().unbind(),
        read: None,
    };
    Ok(host_awaitable(py, Box::new(body))?.into_any())
}

struct Raced {
    tool: Py<PyAny>,
    ctx: Py<PyAny>,
    final_args: Py<PyAny>,
    effective_timeout: f64,
    cancel_event: Py<PyAny>,
    read: Option<RacedRead>,
}

struct RacedRead {
    tool: Arc<dyn protocore::ports::tools::Tool>,
    tool_name: String,
    ctx: protocore::contracts::tools::ToolContext,
    final_args: Map<String, Value>,
    cancel: Arc<dyn protocore::ports::drive::CancelEventPort>,
    drain_seconds: f64,
    ports: Arc<arc_swap::ArcSwap<protocore::ports::Ports>>,
}

impl TurnBody for Raced {
    fn admit(&mut self, py: Python<'_>) -> PyResult<()> {
        let tool = self.tool.bind(py);
        let ctx = self.ctx.bind(py);
        let tool_name = match tool.getattr("name") {
            Ok(name) => name.str()?.to_string(),
            Err(_) => tool.get_type().name()?.to_string(),
        };
        self.read = Some(RacedRead {
            tool: crate::compat::detect::tool(tool)?,
            tool_name,
            ctx: tool_context_of(ctx)?,
            final_args: Map::<String, Value>::from_host(self.final_args.bind(py))?,
            cancel: crate::compat::detect::cancel_event(self.cancel_event.bind(py)),
            drain_seconds: constants_of(ctx)?.tool_cancel_drain_seconds,
            ports: crate::rt::callable::no_ports(py),
        });
        Ok(())
    }

    fn events(&self) -> crate::rt::drive::EventToPy {
        crate::bind::leaves::events::turn_event_to_py
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let read = self.read.expect("admitted");
        let effective_timeout = self.effective_timeout;
        Box::pin(async move {
            let timer = PyLoopTimer::new(drive.clone());
            let scope: Arc<dyn protocore::ports::DriveScope> = drive.clone();
            let cx = CallCx::new(
                scope,
                read.ports.clone(),
                drive.id(),
                read.ctx.run_id.clone(),
                read.ctx.tenant_id.clone(),
            );
            let raced = core::invoke_tool_raced_with_cancel(
                &timer,
                &cx,
                read.tool.as_ref(),
                &read.tool_name,
                &read.ctx,
                &read.final_args,
                effective_timeout,
                read.cancel.as_ref(),
                read.drain_seconds,
            )
            .await;
            if let Some(handle) = read.ctx.run_state.clone() {
                crate::rt::gil::py_enter(|py| {
                    if let Some(state) =
                        crate::bind::contracts_core::run_state::host_state(py, &handle)
                    {
                        let _ = push_native_writes(&state, &handle);
                    }
                });
            }
            match raced {
                Ok(Timed::Done(Ok(result))) => {
                    Ok(Some(Box::new(Answered(result)) as Box<dyn IntoPy>))
                }
                Ok(Timed::Done(Err(error))) => Err(TurnFailure::Port(error)),
                Ok(Timed::Elapsed) => Err(TurnFailure::Raise(Box::new(|_py| {
                    pyo3::exceptions::PyTimeoutError::new_err(())
                }))),
                Err(error) => Err(failure_of(error)),
            }
        })
    }
}

struct Answered(protocore::contracts::types::ToolResult);

impl IntoPy for Answered {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        model_to_host(py, "protocore.contracts.types.ToolResult", &self.0)
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_patterns(&ns)?;
    ns.add(
        "_ARGUMENT_ERRORS",
        PyTuple::new(
            py,
            [
                py.get_type::<PyTypeError>(),
                py.get_type::<PyValueError>(),
                py.get_type::<pyo3::exceptions::PyKeyError>(),
            ],
        )?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_admission_deferred, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_metadata_flag, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_resolve_max_data_nesting_depth, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_run_constants, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_coerce_non_negative_int, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_resolve_tool_timeout_seconds, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_run_cancel_event, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_tool_cancel_drain_seconds, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_invoke_tool_raced_with_cancel, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_record_tool_call_soft_cap_warning, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_append_soft_cap_warning_to_content, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_merge_soft_cap_warning_metadata, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_annotate_tool_result_event, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_contract_hallucination_hint, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_dispatch_replay_metadata, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_nesting_exceeds, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_declared_allowlist, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_unseen_tool_signature, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
