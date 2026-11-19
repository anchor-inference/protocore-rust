// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `persist_correctness`, `commit_usage` and `mark_intent_recovery` of
//! `protocore.runtime.correctness_bind` (`correctness_bind.py:16-52`,
//! `109-125`), and the `_logger` of `protocore.runtime.execution_profile`.
//!
//! The reference's three functions take any engine (`engine: Any`) and read
//! it through its attributes; so do these. The functions they call are looked
//! up by their module names when they run, as the reference's imports inside
//! the body and its module globals are: a host that replaced
//! `usage_ledger.append_usage`, `telemetry.start_span`,
//! `telemetry.mark_recovery` or `correctness_bind.persist_correctness` has its
//! replacement called. Nothing of a turn calls these: the native turn commits
//! usage and marks recoveries itself.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.correctness_bind";
const PROFILE_MODULE: &str = "protocore.runtime.execution_profile";

/// `TurnEvent(type=EventType.<member>, run_id=engine.config.run_id, payload=payload)`.
fn turn_event<'py>(
    engine: &Bound<'py, PyAny>,
    member: &str,
    payload: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let kind = facade_attr(py, "protocore.runtime.events", "EventType")?.getattr(member)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("type", kind)?;
    kwargs.set_item("run_id", engine.getattr("config")?.getattr("run_id")?)?;
    kwargs.set_item("payload", payload)?;
    facade_attr(py, "protocore.runtime.events", "TurnEvent")?.call((), Some(&kwargs))
}

/// The default `0` of a token count, evaluated by the argument parsing of
/// `commit_usage`: in a call from Python, on a thread that holds the GIL and
/// no native lock (the parsing takes none). So it takes the interpreter
/// token the thread already has instead of entering again through
/// `rt::gil::py_enter`, which a default expression cannot be handed.
#[allow(clippy::disallowed_methods)]
fn zero() -> Py<PyAny> {
    // SAFETY: only the signature of `commit_usage` below calls this, while
    // its wrapper parses the arguments of a call from Python - with the GIL
    // held by this thread for the length of the call.
    let py = unsafe { Python::assume_attached() };
    0i64.into_pyobject(py).expect("an int").into_any().unbind()
}

/// `persist_correctness(engine)`: the engine's `persist_correctness` writer,
/// called with the engine when it has a callable one.
#[pyfunction]
fn persist_correctness(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let writer = match engine.getattr("persist_correctness") {
        Ok(writer) => writer,
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(engine.py()) => {
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    if writer.is_callable() {
        writer.call1((engine,))?;
    }
    Ok(())
}

/// `commit_usage(engine, *, kind, input_tokens=0, output_tokens=0, success,
/// operation_id=None)`: one usage row appended to `engine.usage_rows` when
/// the run keeps the ledger, the correctness state persisted, and the
/// `usage_committed` event of the last row (`None` when the ledger is off
/// or holds no row).
#[pyfunction]
#[pyo3(signature = (engine, *, kind, input_tokens = zero(), output_tokens = zero(), success, operation_id = None))]
fn commit_usage<'py>(
    engine: &Bound<'py, PyAny>,
    kind: &Bound<'py, PyAny>,
    input_tokens: Py<PyAny>,
    output_tokens: Py<PyAny>,
    success: &Bound<'py, PyAny>,
    operation_id: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let config = engine.getattr("config")?;
    let rc = config.getattr("rc")?;
    if !rc.getattr("usage_ledger_enabled")?.is_truthy()? {
        return Ok(py.None().into_bound(py));
    }
    let append_usage = py
        .import("protocore.runtime.usage_ledger")?
        .getattr("append_usage")?;
    let rows = PyList::new(
        py,
        engine
            .getattr("usage_rows")?
            .try_iter()?
            .collect::<PyResult<Vec<_>>>()?,
    )?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("kind", kind)?;
    kwargs.set_item("run_id", config.getattr("run_id")?)?;
    kwargs.set_item("input_tokens", input_tokens)?;
    kwargs.set_item("output_tokens", output_tokens)?;
    kwargs.set_item("success", success)?;
    kwargs.set_item(
        "operation_id",
        operation_id.unwrap_or_else(|| py.None().into_bound(py)),
    )?;
    kwargs.set_item("rc", rc)?;
    engine.setattr("usage_rows", append_usage.call((rows,), Some(&kwargs))?)?;
    facade_attr(py, MODULE, "persist_correctness")?.call1((engine,))?;
    let rows = engine.getattr("usage_rows")?;
    if !rows.is_truthy()? {
        return Ok(py.None().into_bound(py));
    }
    let last = rows.get_item(-1)?;
    turn_event(engine, "USAGE_COMMITTED", &last.call_method0("to_dict")?)
}

/// `mark_intent_recovery(engine, intent)`: a `tool` span marked as the
/// recovery of the intent, appended to `engine.spans`, and its
/// `recovery_marked` event (no event when telemetry marks nothing).
#[pyfunction]
fn mark_intent_recovery<'py>(
    engine: &Bound<'py, PyAny>,
    intent: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let py = engine.py();
    let telemetry = py.import("protocore.runtime.telemetry")?;
    let events = PyList::empty(py);
    let span_kwargs = PyDict::new(py);
    span_kwargs.set_item("rc", engine.getattr("config")?.getattr("rc")?)?;
    let tool = match intent.getattr("tool_name") {
        Ok(tool) => tool,
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            "".into_pyobject(py)?.into_any()
        }
        Err(err) => return Err(err),
    };
    span_kwargs.set_item("tool", tool)?;
    let span = telemetry
        .getattr("start_span")?
        .call(("tool",), Some(&span_kwargs))?;
    let operation = match intent.getattr("operation_id") {
        Ok(found) => found,
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            "".into_pyobject(py)?.into_any()
        }
        Err(err) => return Err(err),
    };
    let mark_kwargs = PyDict::new(py);
    mark_kwargs.set_item("intent_id", operation.str()?)?;
    let marked = telemetry
        .getattr("mark_recovery")?
        .call((span,), Some(&mark_kwargs))?;
    if !marked.is_none() {
        engine
            .getattr("spans")?
            .call_method1("append", (&marked,))?;
        events.append(turn_event(
            engine,
            "RECOVERY_MARKED",
            &marked.call_method0("to_dict")?,
        )?)?;
    }
    Ok(events)
}

/// `execution_profile._logger`, `get_logger(__name__)`.
fn profile_lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (PROFILE_MODULE,))?
                .unbind(),
        ),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(persist_correctness, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(commit_usage, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(mark_intent_recovery, &ns)?)?;
    crate::bind::leaves::publish_lazy(m, PROFILE_MODULE, profile_lazy)?;
    Ok(())
}
