// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.forced_terminal` over
//! `protocore::runtime::forced_terminal`.

use protocore::runtime::forced_terminal as core;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyModule;

use crate::bind::leaves::{add_function, publish_lazy};
use crate::engine::core::QueryEngineCore;
use crate::surface::namespace;

use super::common::{frozenset, logger, native_engine};

const MODULE: &str = "protocore.runtime.forced_terminal";

/// `is_armed(engine)`: any object; a foreign one is read as the pin reads
/// it, `bool(getattr(engine, "_terminal_call_forced", False))`.
#[pyfunction]
fn is_armed(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    if engine.cast::<QueryEngineCore>().is_ok() {
        return Ok(core::is_armed(&native_engine(engine)?));
    }
    match engine.getattr("_terminal_call_forced") {
        Ok(value) => value.is_truthy(),
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(engine.py()) => {
            Ok(false)
        }
        Err(err) => Err(err),
    }
}

/// `request_mode(engine)`: any object, as [`is_armed`].
#[pyfunction]
fn request_mode(engine: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let py = engine.py();
    if engine.cast::<QueryEngineCore>().is_ok() {
        return Ok(core::request_mode(&native_engine(engine)?)
            .map(|mode| pyo3::types::PyString::new(py, &mode).into_any().unbind()));
    }
    if !is_armed(engine)? {
        return Ok(None);
    }
    let mode = match engine.getattr("_terminal_call_forced_mode") {
        Ok(mode) => mode,
        Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let known = frozenset(py, core::MODES)?;
    Ok(if known.contains(&mode)? {
        Some(mode.unbind())
    } else {
        None
    })
}

/// `set_request_mode(engine, mode)`.
#[pyfunction]
fn set_request_mode(engine: &Bound<'_, PyAny>, mode: Option<&str>) -> PyResult<()> {
    core::set_request_mode(&native_engine(engine)?, mode)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// `arm(engine)`.
#[pyfunction]
fn arm(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::arm(&native_engine(engine)?))
}

/// `release(engine, *, reason)`.
#[pyfunction]
#[pyo3(signature = (engine, *, reason))]
fn release(engine: &Bound<'_, PyAny>, reason: &str) -> PyResult<()> {
    let native = native_engine(engine)?;
    core::release(&native, reason);
    Ok(())
}

/// `attempts_spent(engine)`.
#[pyfunction]
fn attempts_spent(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(core::attempts_spent(&native_engine(engine)?))
}

/// `exhausted(engine)`.
#[pyfunction]
fn exhausted(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::exhausted(&native_engine(engine)?))
}

/// `charge_attempt(engine)`.
#[pyfunction]
fn charge_attempt(engine: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(core::charge_attempt(&native_engine(engine)?))
}

/// `spend_all(engine)`.
#[pyfunction]
fn spend_all(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    core::spend_all(&native_engine(engine)?);
    Ok(())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(logger(py, MODULE)?),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("MODE_TERMINAL", core::MODE_TERMINAL)?;
    ns.add("MODE_ANY_TOOL", core::MODE_ANY_TOOL)?;
    ns.add("MODES", frozenset(py, core::MODES)?)?;
    ns.add("REASON_FORCED", core::REASON_FORCED)?;
    ns.add("REASON_RETRY", core::REASON_RETRY)?;
    ns.add("REASON_EXHAUSTED", core::REASON_EXHAUSTED)?;
    ns.add("REASON_UNAVAILABLE", core::REASON_UNAVAILABLE)?;
    ns.add("REASON_RELEASED", core::REASON_RELEASED)?;
    for function in [
        wrap_pyfunction!(is_armed, &ns)?,
        wrap_pyfunction!(request_mode, &ns)?,
        wrap_pyfunction!(set_request_mode, &ns)?,
        wrap_pyfunction!(arm, &ns)?,
        wrap_pyfunction!(release, &ns)?,
        wrap_pyfunction!(attempts_spent, &ns)?,
        wrap_pyfunction!(exhausted, &ns)?,
        wrap_pyfunction!(charge_attempt, &ns)?,
        wrap_pyfunction!(spend_all, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    publish_lazy(m, MODULE, lazy)
}
