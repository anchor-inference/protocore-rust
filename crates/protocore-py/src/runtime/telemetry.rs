// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use indexmap::IndexMap;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyTuple};
use serde_json::Value;

use protocore::runtime::telemetry::{self, SPAN_NAMES, Span};

use crate::compat::{json_to_py, kwargs_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// One span: a name from the closed set and whatever identifies this instance.
#[pyclass(
    frozen,
    subclass,
    name = "Span",
    module = "protocore.runtime.telemetry"
)]
pub(crate) struct PySpan {
    inner: Mutex<Span>,
}

impl PySpan {
    fn read(&self) -> Span {
        self.inner.lock().expect("span").clone()
    }

    fn wrap(py: Python<'_>, inner: Span) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

#[pymethods]
impl PySpan {
    #[new]
    #[pyo3(signature = (name, attributes=None))]
    fn new(name: String, attributes: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        let attributes = match attributes {
            None => IndexMap::new(),
            Some(obj) if obj.is_none() => IndexMap::new(),
            Some(obj) => match crate::compat::py_to_value(&obj)? {
                Value::Object(map) => map.into_iter().collect(),
                _ => IndexMap::new(),
            },
        };
        Ok(Self {
            inner: Mutex::new(Span { name, attributes }),
        })
    }

    #[getter]
    fn name(&self) -> String {
        self.read().name
    }

    #[setter]
    fn set_name(&self, value: String) {
        self.inner.lock().expect("span").name = value;
    }

    #[getter]
    fn attributes(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(
            py,
            &Value::Object(self.read().attributes.into_iter().collect()),
        )
    }

    #[setter]
    fn set_attributes(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        let attributes = match crate::compat::py_to_value(&value)? {
            Value::Object(map) => map.into_iter().collect(),
            _ => IndexMap::new(),
        };
        self.inner.lock().expect("span").attributes = attributes;
        Ok(())
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (key, value) in self.read().to_map() {
            out.set_item(key, json_to_py(py, &value)?)?;
        }
        Ok(out.into_any().unbind())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.read() == o.get().read())
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        let span = self.read();
        format!(
            "Span(name={:?}, attributes={:?})",
            span.name, span.attributes
        )
    }
}

/// Open a span, or nothing while spans are off.
#[pyfunction]
#[pyo3(name = "start_span")]
#[pyo3(signature = (name, *, rc, **attributes))]
fn start_span_py(
    py: Python<'_>,
    name: &str,
    rc: Bound<'_, PyAny>,
    attributes: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let constants = snapshot_from_py(&rc)?;
    let carried: IndexMap<String, Value> = match kwargs_to_value(attributes)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    };
    match telemetry::start_span(name, &constants, carried).map_err(PyValueError::new_err)? {
        None => Ok(py.None()),
        Some(span) => Ok(PySpan::wrap(py, span)?.into_any()),
    }
}

/// Mark a span as belonging to a recovery, naming the intent it recovers.
#[pyfunction]
#[pyo3(name = "mark_recovery")]
#[pyo3(signature = (span, *, intent_id))]
fn mark_recovery_py(
    py: Python<'_>,
    span: Bound<'_, PyAny>,
    intent_id: &str,
) -> PyResult<Py<PyAny>> {
    let Ok(held) = span.cast::<PySpan>() else {
        return Ok(py.None());
    };
    let marked = telemetry::mark_recovery(Some(held.get().read()), intent_id);
    match marked {
        None => Ok(py.None()),
        Some(updated) => {
            // The reference marks the span it was handed and returns that same
            // object, so a caller holding it sees the mark.
            *held.get().inner.lock().expect("span") = updated;
            Ok(held.clone().unbind().into_any())
        }
    }
}

/// Whether this attribute is safe to promote to a metric label.
#[pyfunction]
#[pyo3(name = "is_prometheus_safe_label")]
fn is_prometheus_safe_label_py(key: &str) -> bool {
    telemetry::is_prometheus_safe_label(key)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "telemetry", "protocore._native.runtime.telemetry")?;
    m.add("SPAN_NAMES", PyTuple::new(m.py(), SPAN_NAMES)?)?;
    m.add_class::<PySpan>()?;
    m.add_function(wrap_pyfunction!(start_span_py, &m)?)?;
    m.add_function(wrap_pyfunction!(mark_recovery_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_prometheus_safe_label_py, &m)?)?;
    Ok(())
}
