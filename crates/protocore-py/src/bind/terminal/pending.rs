// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.pending_reads` over `protocore::runtime::pending_reads`.

use protocore::contracts::types::PENDING_READS_METADATA_KEY;
use protocore::runtime::pending_reads::{self as core, with_state};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};
use serde_json::{Map, Value};

use crate::bind::leaves::{add_function, publish_lazy};
use crate::surface::namespace;

use super::common::{logger, native_engine};

const MODULE: &str = "protocore.runtime.pending_reads";

/// The part of a result's metadata the gate reads: the declaration under
/// its key, when it is a list or tuple (other values, and other keys, are
/// never read by the pin, so they are not converted).
fn declaration(metadata: Option<&Bound<'_, PyAny>>) -> PyResult<Option<Map<String, Value>>> {
    let Some(metadata) = metadata.filter(|m| !m.is_none()) else {
        return Ok(None);
    };
    if !metadata.is_truthy()? {
        return Ok(None);
    }
    let raw = match metadata.cast::<PyDict>() {
        Ok(dict) => dict.get_item(PENDING_READS_METADATA_KEY)?,
        Err(_) => Some(metadata.call_method1("get", (PENDING_READS_METADATA_KEY,))?)
            .filter(|v| !v.is_none()),
    };
    let mut map = Map::new();
    if let Some(raw) = raw
        && (raw.is_instance_of::<PyList>() || raw.is_instance_of::<PyTuple>())
    {
        let items: Vec<Value> = raw
            .try_iter()?
            .map(|item| {
                let item = item?;
                Ok(match item.extract::<String>() {
                    Ok(text) if item.is_instance_of::<pyo3::types::PyString>() => {
                        Value::String(text)
                    }
                    _ => Value::Null,
                })
            })
            .collect::<PyResult<_>>()?;
        map.insert(PENDING_READS_METADATA_KEY.into(), Value::Array(items));
    }
    Ok(Some(map))
}

/// `forced_tool_name(engine)`.
#[pyfunction]
fn forced_tool_name(engine: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let native = native_engine(engine)?;
    Ok(with_state(&native, |_, cx| core::forced_tool_name(cx)))
}

/// `is_enabled(engine)`.
#[pyfunction]
fn is_enabled(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_enabled(&native_engine(engine)?.rc()))
}

/// `_normalise(path)`.
#[pyfunction]
fn _normalise(path: &str) -> String {
    core::normalise(path)
}

/// `_same_file(declared, read)`.
#[pyfunction]
fn _same_file(declared: &str, read: &str) -> bool {
    core::same_file(declared, read)
}

/// `_already_read(engine, path)`.
#[pyfunction]
fn _already_read(engine: &Bound<'_, PyAny>, path: &str) -> PyResult<bool> {
    Ok(with_state(&native_engine(engine)?, |s, _| {
        s.already_read(path)
    }))
}

/// `_abandoned(engine, path)`.
#[pyfunction]
fn _abandoned(engine: &Bound<'_, PyAny>, path: &str) -> PyResult<bool> {
    Ok(with_state(&native_engine(engine)?, |s, _| {
        s.abandoned_path(path)
    }))
}

/// `_declared_paths(metadata)`: a tuple.
#[pyfunction]
fn _declared_paths<'py>(
    py: Python<'py>,
    metadata: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyTuple>> {
    let declared = core::declared_paths(declaration(metadata)?.as_ref());
    PyTuple::new(py, declared)
}

/// `observe_tool_result(engine, tool_call, metadata, *, is_error)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, metadata, *, is_error))]
fn observe_tool_result(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    metadata: Option<&Bound<'_, PyAny>>,
    is_error: bool,
) -> PyResult<()> {
    let native = native_engine(engine)?;
    if !core::is_enabled(&native.rc()) {
        return Ok(());
    }
    let call = super::common::tool_call(tool_call)?;
    let metadata = declaration(metadata)?;
    with_state(&native, |s, cx| {
        s.observe_tool_result(cx, &call, metadata.as_ref(), is_error);
    });
    Ok(())
}

/// `_record_read(engine, read_path)`.
#[pyfunction]
fn _record_read(engine: &Bound<'_, PyAny>, read_path: &str) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, _| s.record_read(read_path));
    Ok(())
}

/// `_record_declarations(engine, declared)`.
#[pyfunction]
fn _record_declarations(engine: &Bound<'_, PyAny>, declared: Vec<String>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, cx| {
        s.record_declarations(cx, &declared);
    });
    Ok(())
}

/// `peek_forced_tool(engine)`.
#[pyfunction]
fn peek_forced_tool(engine: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(with_state(&native_engine(engine)?, |s, cx| {
        s.peek_forced_tool(cx)
    }))
}

/// `_attempts_exhausted(engine)`.
#[pyfunction]
fn _attempts_exhausted(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(with_state(&native_engine(engine)?, |s, cx| {
        s.attempts_exhausted(cx.rc)
    }))
}

/// `charge_forced_attempt(engine)`.
#[pyfunction]
fn charge_forced_attempt(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, cx| s.charge_forced_attempt(cx));
    Ok(())
}

/// `note_not_forced(engine, *, reason)`.
#[pyfunction]
#[pyo3(signature = (engine, *, reason))]
fn note_not_forced(engine: &Bound<'_, PyAny>, reason: &str) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, cx| {
        s.note_not_forced(cx, reason)
    });
    Ok(())
}

/// `release_exhausted(engine)`: the abandoned paths as a tuple.
#[pyfunction]
fn release_exhausted<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    let abandoned = with_state(&native_engine(engine)?, |s, cx| s.release_exhausted(cx));
    PyTuple::new(engine.py(), abandoned)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(logger(py, MODULE)?),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    for function in [
        wrap_pyfunction!(forced_tool_name, &ns)?,
        wrap_pyfunction!(is_enabled, &ns)?,
        wrap_pyfunction!(_normalise, &ns)?,
        wrap_pyfunction!(_same_file, &ns)?,
        wrap_pyfunction!(_already_read, &ns)?,
        wrap_pyfunction!(_abandoned, &ns)?,
        wrap_pyfunction!(_declared_paths, &ns)?,
        wrap_pyfunction!(observe_tool_result, &ns)?,
        wrap_pyfunction!(_record_read, &ns)?,
        wrap_pyfunction!(_record_declarations, &ns)?,
        wrap_pyfunction!(peek_forced_tool, &ns)?,
        wrap_pyfunction!(_attempts_exhausted, &ns)?,
        wrap_pyfunction!(charge_forced_attempt, &ns)?,
        wrap_pyfunction!(note_not_forced, &ns)?,
        wrap_pyfunction!(release_exhausted, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    publish_lazy(m, MODULE, lazy)
}
