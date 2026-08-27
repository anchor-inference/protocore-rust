// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyAttributeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyFloat, PyInt, PyModule};

use protocore::runtime::deadline_clock::{
    DeadlineClockRestore, DeadlineField, consumed_deadline_seconds, parse_deadline_seconds,
    restore_deadline_clock,
};

use crate::compat::register_submodule;

const FACADE: &str = "protocore.runtime.deadline_clock";

pyo3::create_exception!(
    deadline_clock,
    InvalidDeadlineSnapshot,
    PyValueError,
    "The persisted deadline clock is not a finite nonnegative number."
);

/// Read one persisted field, keeping a boolean distinguishable from a number.
pub(crate) fn field_from_py(obj: &Bound<'_, PyAny>) -> DeadlineField {
    if obj.is_instance_of::<PyBool>() {
        return DeadlineField::Bool(obj.extract::<bool>().unwrap_or(false));
    }
    if obj.is_instance_of::<PyInt>() || obj.is_instance_of::<PyFloat>() {
        return match obj.extract::<f64>() {
            Ok(value) => DeadlineField::Number(value),
            Err(_) => DeadlineField::Other,
        };
    }
    DeadlineField::Other
}

fn refused(message: String) -> PyErr {
    PyErr::new::<InvalidDeadlineSnapshot, _>(message)
}

/// The validated epoch and the monotonic anchor that preserves consumed time.
#[pyclass(
    frozen,
    subclass,
    name = "DeadlineClockRestore",
    module = "protocore.runtime.deadline_clock"
)]
pub(crate) struct PyDeadlineClockRestore {
    inner: DeadlineClockRestore,
}

#[pymethods]
impl PyDeadlineClockRestore {
    #[new]
    #[pyo3(signature = (epoch, monotonic_anchor, elapsed_seconds))]
    fn new(epoch: f64, monotonic_anchor: f64, elapsed_seconds: f64) -> Self {
        Self {
            inner: DeadlineClockRestore {
                epoch,
                monotonic_anchor,
                elapsed_seconds,
            },
        }
    }

    #[getter]
    fn epoch(&self) -> f64 {
        self.inner.epoch
    }

    #[getter]
    fn monotonic_anchor(&self) -> f64 {
        self.inner.monotonic_anchor
    }

    #[getter]
    fn elapsed_seconds(&self) -> f64 {
        self.inner.elapsed_seconds
    }

    fn __setattr__(&self, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyAttributeError::new_err(format!(
            "cannot assign to field {name:?}"
        )))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "DeadlineClockRestore(epoch={}, monotonic_anchor={}, elapsed_seconds={})",
            self.inner.epoch, self.inner.monotonic_anchor, self.inner.elapsed_seconds
        )
    }
}

/// Return a finite nonnegative duration or epoch, or refuse before any restore.
#[pyfunction]
#[pyo3(name = "parse_deadline_seconds", signature = (value, *, field_name))]
fn parse_deadline_seconds_py(value: Bound<'_, PyAny>, field_name: &str) -> PyResult<f64> {
    parse_deadline_seconds(&field_from_py(&value), field_name).map_err(|e| refused(e.0))
}

/// Seconds already charged to the budget, or `0.0` when the clock is unstamped.
#[pyfunction]
#[pyo3(name = "consumed_deadline_seconds", signature = (*, started_monotonic, now_monotonic))]
fn consumed_deadline_seconds_py(started_monotonic: f64, now_monotonic: f64) -> f64 {
    consumed_deadline_seconds(started_monotonic, now_monotonic)
}

/// Validate the snapshot fields and re-anchor without restarting elapsed.
#[pyfunction]
#[pyo3(
    name = "restore_deadline_clock",
    signature = (*, persisted_epoch=None, persisted_elapsed=None, now_wall, now_monotonic)
)]
fn restore_deadline_clock_py(
    py: Python<'_>,
    persisted_epoch: Option<Bound<'_, PyAny>>,
    persisted_elapsed: Option<Bound<'_, PyAny>>,
    now_wall: f64,
    now_monotonic: f64,
) -> PyResult<Py<PyDeadlineClockRestore>> {
    let epoch = match persisted_epoch {
        Some(obj) => field_from_py(&obj),
        None => DeadlineField::Number(0.0),
    };
    let elapsed = match persisted_elapsed {
        Some(obj) => field_from_py(&obj),
        None => DeadlineField::Number(0.0),
    };
    let restored = restore_deadline_clock(&epoch, &elapsed, now_wall, now_monotonic)
        .map_err(|e| refused(e.0))?;
    Py::new(py, PyDeadlineClockRestore { inner: restored })
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "deadline_clock",
        "protocore._native.runtime.deadline_clock",
    )?;
    let exception = m.py().get_type::<InvalidDeadlineSnapshot>();
    exception.setattr("__module__", FACADE)?;
    m.add("InvalidDeadlineSnapshot", exception)?;
    m.add_class::<PyDeadlineClockRestore>()?;
    m.add_function(wrap_pyfunction!(parse_deadline_seconds_py, &m)?)?;
    m.add_function(wrap_pyfunction!(consumed_deadline_seconds_py, &m)?)?;
    m.add_function(wrap_pyfunction!(restore_deadline_clock_py, &m)?)?;
    Ok(())
}
