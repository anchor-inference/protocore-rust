// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` that belong to the dispatch:
//! the helpers around one dispatched call the pin's tests reach directly.
//!
//! They take the reference's duck-typed objects (an engine that is only
//! `history` and `run_state`, an outcome of any shape that has the fields),
//! so they read those objects and hand the decisions to the crate's
//! functions.

use std::collections::HashSet;

use protocore::contracts::types::ToolCall;
use protocore::runtime::query::dispatch as core;
use protocore::runtime::tool_dispatch::{
    DISPATCH_STRUCTURED_ERROR_METADATA_KEY, DispatchOutcome,
    STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY, STRUCTURED_ERROR_REASON_KEY,
};
use protocore::runtime::tool_preconditions::record_satisfaction;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PySet, PyString};
use serde_json::{Map, Value};

use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.runtime.query";
const TYPES: &str = "protocore.contracts.types";
const SEED_KEY: &str = "protocore.session_history_seed";

/// `_this_run_messages(engine)`: the history without the seeded turns of
/// earlier runs.
#[pyfunction]
fn _this_run_messages<'py>(
    engine: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, pyo3::types::PyList>> {
    let py = engine.py();
    let out = pyo3::types::PyList::empty(py);
    for message in engine.getattr("history")?.try_iter()? {
        let message = message?;
        let seeded = message
            .getattr("metadata")?
            .call_method1("get", (SEED_KEY,))?;
        if !seeded.is(PyBool::new(py, true)) {
            out.append(message)?;
        }
    }
    Ok(out)
}

/// `_rehydrate_satisfied_from_history(engine)`: the run's satisfied set,
/// rebuilt from this run's paired, successful tool calls when it is empty.
#[pyfunction]
fn _rehydrate_satisfied_from_history(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    let state = engine.getattr("run_state")?;
    if state.getattr("satisfied_preconditions")?.is_truthy()? {
        return Ok(());
    }
    let run_messages = _this_run_messages(engine)?;
    if run_messages.is_empty() {
        return Ok(());
    }
    let use_block = facade_attr(py, TYPES, "ToolUseBlock")?;
    let result_block = facade_attr(py, TYPES, "ToolResultBlock")?;
    let json_loads = py.import("json")?.getattr("loads")?;
    let mut pending: std::collections::HashMap<String, (String, Map<String, Value>)> =
        std::collections::HashMap::new();
    let mut rebuilt: HashSet<String> = HashSet::new();
    for message in run_messages.iter() {
        for block in message.getattr("content_blocks")?.try_iter()? {
            let block = block?;
            if block.is_instance(&use_block)? {
                let decoded = match json_loads.call1((block.getattr("arguments_json")?,)) {
                    Ok(v) => Some(v),
                    Err(e)
                        if e.is_instance_of::<pyo3::exceptions::PyTypeError>(py)
                            || e.is_instance_of::<pyo3::exceptions::PyValueError>(py) =>
                    {
                        None
                    }
                    Err(e) => return Err(e),
                };
                let arguments = match decoded {
                    Some(d) if d.is_instance_of::<PyDict>() => {
                        <Map<String, Value> as crate::compat::convert::FromHost>::from_host(&d)?
                    }
                    _ => Map::new(),
                };
                pending.insert(
                    block.getattr("tool_call_id")?.extract()?,
                    (block.getattr("name")?.extract()?, arguments),
                );
            } else if block.is_instance(&result_block)?
                && !block.getattr("is_error")?.is_truthy()?
            {
                let id: String = block.getattr("tool_call_id")?.extract()?;
                if let Some((tool_name, arguments)) = pending.remove(&id) {
                    record_satisfaction(&tool_name, &arguments, &mut rebuilt, None);
                }
            }
        }
    }
    if !rebuilt.is_empty() {
        let set = PySet::new(py, rebuilt.iter())?;
        state.setattr("satisfied_preconditions", set)?;
    }
    Ok(())
}

/// `_resolve_max_consecutive_tool_errors(engine)`.
#[pyfunction]
fn _resolve_max_consecutive_tool_errors(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    let py = engine.py();
    let rc = engine.getattr("config")?.getattr("rc")?;
    let raw = match rc.getattr("max_consecutive_tool_errors") {
        Ok(v) => v,
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            3_i64.into_pyobject(py)?.into_any()
        }
        Err(e) => return Err(e),
    };
    let value = match py.import("builtins")?.getattr("int")?.call1((raw,)) {
        Ok(v) => v.extract::<i64>()?,
        Err(e)
            if e.is_instance_of::<pyo3::exceptions::PyTypeError>(py)
                || e.is_instance_of::<pyo3::exceptions::PyValueError>(py) =>
        {
            return Ok(3);
        }
        Err(e) => return Err(e),
    };
    Ok(if value >= 2 { value } else { 3 })
}

/// The part of an outcome the finalization hint reads: its text and the two
/// keys of a structured error it decides on.
fn hint_outcome(outcome: &Bound<'_, PyAny>) -> PyResult<DispatchOutcome> {
    let py = outcome.py();
    let content: String = outcome.getattr("content")?.extract()?;
    let mut native = DispatchOutcome::new(
        ToolCall::new(String::new(), Map::new()),
        false,
        content,
        false,
    );
    let metadata = outcome.getattr("metadata")?;
    if metadata.is_truthy()? {
        let structured = metadata.call_method1("get", (DISPATCH_STRUCTURED_ERROR_METADATA_KEY,))?;
        if let Ok(structured) = structured.cast::<PyDict>() {
            let mut read = Map::new();
            if let Some(flag) =
                structured.get_item(STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY)?
                && flag.is(PyBool::new(py, true))
            {
                read.insert(
                    STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY.into(),
                    Value::Bool(true),
                );
            }
            if let Some(reason) = structured.get_item(STRUCTURED_ERROR_REASON_KEY)?
                && let Ok(reason) = reason.cast::<PyString>()
            {
                read.insert(
                    STRUCTURED_ERROR_REASON_KEY.into(),
                    Value::String(reason.to_str()?.to_owned()),
                );
            }
            let mut bag = Map::new();
            bag.insert(
                DISPATCH_STRUCTURED_ERROR_METADATA_KEY.into(),
                Value::Object(read),
            );
            native.metadata = Some(bag);
        }
    }
    Ok(native)
}

/// `_tool_result_content_with_finalization_hint(outcome)`.
#[pyfunction]
fn _tool_result_content_with_finalization_hint(outcome: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(core::tool_result_content_with_finalization_hint(
        &hint_outcome(outcome)?,
    ))
}

/// `_result_block_from_outcome(tool_call_id, outcome)`: the block, its
/// metadata, images and references the outcome's own objects.
#[pyfunction]
fn _result_block_from_outcome<'py>(
    tool_call_id: &Bound<'py, PyAny>,
    outcome: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = outcome.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("tool_call_id", tool_call_id)?;
    kwargs.set_item(
        "content",
        _tool_result_content_with_finalization_hint(outcome)?,
    )?;
    kwargs.set_item("is_error", outcome.getattr("is_error")?)?;
    let metadata = outcome.getattr("metadata")?;
    if metadata.is_truthy()? {
        kwargs.set_item("metadata", metadata)?;
    } else {
        kwargs.set_item("metadata", PyDict::new(py))?;
    }
    let canonical_ref = outcome.getattr("canonical_ref")?;
    if canonical_ref.is_none() {
        kwargs.set_item("canonical_content", outcome.getattr("canonical_content")?)?;
    } else {
        kwargs.set_item("canonical_content", py.None())?;
    }
    kwargs.set_item("canonical_ref", canonical_ref)?;
    kwargs.set_item("path", outcome.getattr("path")?)?;
    kwargs.set_item("images", outcome.getattr("images")?)?;
    facade_attr(py, TYPES, "ToolResultBlock")?.call((), Some(&kwargs))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_this_run_messages, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_rehydrate_satisfied_from_history, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_resolve_max_consecutive_tool_errors, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_tool_result_content_with_finalization_hint, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_result_block_from_outcome, &ns)?,
    )?;
    Ok(())
}
