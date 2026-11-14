// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.deadline_clock`: `parse_deadline_seconds`,
//! `consumed_deadline_seconds` and `restore_deadline_clock`.
//!
//! The value of a persisted number is read as the reference's
//! `isinstance(value, (int, float))` reads it (a `bool` and anything else is
//! refused); the validation and the re-anchoring are the crate's.

use protocore::runtime::deadline_clock::{
    DeadlineValue, consumed_deadline_seconds as consumed, parse_deadline_seconds as parse,
    restore_deadline_clock as restore,
};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt};

use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.deadline_clock";

/// What the reference's `object` parameter holds.
fn value_of(object: &Bound<'_, PyAny>) -> PyResult<DeadlineValue> {
    if object.is_instance_of::<PyBool>() {
        return Ok(DeadlineValue::Bool(object.extract()?));
    }
    if object.is_instance_of::<PyInt>() {
        // `float(value)` of an int too large for a float raises
        // `OverflowError`, as the reference does.
        let as_float: f64 = object.call_method0("__float__")?.extract()?;
        return Ok(match object.extract::<i64>() {
            Ok(small) => DeadlineValue::Int(small),
            Err(_) => DeadlineValue::Float(as_float),
        });
    }
    if let Ok(float) = object.cast::<PyFloat>() {
        return Ok(DeadlineValue::Float(float.value()));
    }
    Ok(DeadlineValue::Other)
}

fn invalid(py: Python<'_>, message: String) -> PyErr {
    match facade_attr(py, MODULE, "InvalidDeadlineSnapshot") {
        Ok(class) => match class.call1((message,)) {
            Ok(instance) => PyErr::from_value(instance),
            Err(error) => error,
        },
        Err(error) => error,
    }
}

/// Return a finite nonnegative duration/epoch, or raise before any restore.
#[pyfunction]
#[pyo3(signature = (value, *, field_name))]
fn parse_deadline_seconds(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    field_name: &str,
) -> PyResult<f64> {
    parse(value_of(value)?, field_name).map_err(|error| invalid(py, error.0))
}

/// Seconds already charged to the budget, or 0.0 when the clock is unstamped.
#[pyfunction]
#[pyo3(signature = (*, started_monotonic, now_monotonic))]
fn consumed_deadline_seconds(started_monotonic: f64, now_monotonic: f64) -> f64 {
    consumed(started_monotonic, now_monotonic)
}

/// Validate snapshot fields and re-anchor without restarting elapsed.
///
/// `persisted_epoch` and `persisted_elapsed` default to the float `0.0` when
/// they are not passed; an explicit `None` is read as what it is, which is
/// refused. The signature is spelled by hand for that reason.
#[pyfunction]
#[pyo3(signature = (**kwargs))]
fn restore_deadline_clock<'py>(
    py: Python<'py>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let empty = PyDict::new(py);
    let given = kwargs.unwrap_or(&empty);
    for key in given.keys() {
        let name: String = key.extract()?;
        if !matches!(
            name.as_str(),
            "persisted_epoch" | "persisted_elapsed" | "now_wall" | "now_monotonic"
        ) {
            return Err(crate::types::interpreter::unexpected_keyword(
                py,
                "restore_deadline_clock",
                [
                    "persisted_epoch",
                    "persisted_elapsed",
                    "now_wall",
                    "now_monotonic",
                ],
                &name,
            ));
        }
    }
    let required = |name: &str| -> PyResult<f64> {
        match given.get_item(name)? {
            Some(value) => value.extract(),
            None => Err(PyTypeError::new_err(format!(
                "restore_deadline_clock() missing 1 required keyword-only argument: '{name}'"
            ))),
        }
    };
    let optional = |name: &str| -> PyResult<DeadlineValue> {
        match given.get_item(name)? {
            Some(value) => value_of(&value),
            None => Ok(DeadlineValue::Float(0.0)),
        }
    };
    let now_wall = required("now_wall")?;
    let now_monotonic = required("now_monotonic")?;
    let restored = restore(
        optional("persisted_epoch")?,
        optional("persisted_elapsed")?,
        now_wall,
        now_monotonic,
    )
    .map_err(|error| invalid(py, error.0))?;
    let out = PyDict::new(py);
    out.set_item("epoch", restored.epoch)?;
    out.set_item("monotonic_anchor", restored.monotonic_anchor)?;
    out.set_item("elapsed_seconds", restored.elapsed_seconds)?;
    facade_attr(py, MODULE, "DeadlineClockRestore")?.call((), Some(&out))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(parse_deadline_seconds, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(consumed_deadline_seconds, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(restore_deadline_clock, &ns)?)?;
    Ok(())
}
