// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyModule, PyType};

use protocore::contracts::resilience::{
    ResilienceAction, ResilienceDecision, ResilienceErrorClass, RetryBudgetState, TransportCallSpec,
    RETRYABLE_ERROR_CLASSES,
};

use crate::compat::{
    dump_json, dump_value, frozen_error, json_to_py, kwargs_to_value, load_json, load_value,
    py_to_value, pydantic_validation_error,
};

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

#[pyclass(frozen, name = "ResilienceErrorClass", module = "protocore.contracts.resilience")]
#[derive(Clone, Copy)]
struct PyResilienceErrorClass {
    inner: ResilienceErrorClass,
}

#[pymethods]
impl PyResilienceErrorClass {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return intern_error_class(py, own.get().inner);
        }
        let s: String = if let Ok(v) = value.getattr("value") {
            v.extract().unwrap_or_else(|_| value.extract().unwrap_or_default())
        } else {
            value.extract()?
        };
        intern_error_class(
            py,
            ResilienceErrorClass::parse(&s).map_err(|e| {
                pyo3::exceptions::PyValueError::new_err(e)
            })?,
        )
    }
    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }
    fn __repr__(&self) -> String {
        format!("<ResilienceErrorClass.{v}: '{v}'>", v = self.inner.as_str())
    }
    fn __hash__(&self) -> isize {
        self.inner.as_str().len() as isize
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.inner.as_str() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }
}

#[pyclass(frozen, name = "ResilienceAction", module = "protocore.contracts.resilience")]
#[derive(Clone, Copy)]
struct PyResilienceAction {
    inner: ResilienceAction,
}

#[pymethods]
impl PyResilienceAction {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return intern_action(py, own.get().inner);
        }
        let s: String = value.extract()?;
        intern_action(
            py,
            ResilienceAction::parse(&s).map_err(|e| pyo3::exceptions::PyValueError::new_err(e))?,
        )
    }
    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }
    fn __repr__(&self) -> String {
        format!("<ResilienceAction.{v}: '{v}'>", v = self.inner.as_str())
    }
    fn __hash__(&self) -> isize {
        self.inner.as_str().len() as isize
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.inner.as_str() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }
}

fn intern_error_class(py: Python<'_>, inner: ResilienceErrorClass) -> PyResult<Py<PyResilienceErrorClass>> {
    let m = py.import("protocore._native.contracts.resilience")?;
    let cls = m.getattr("ResilienceErrorClass")?;
    Ok(cls
        .getattr(inner.as_str())?
        .cast::<PyResilienceErrorClass>()?
        .clone()
        .unbind())
}

fn intern_action(py: Python<'_>, inner: ResilienceAction) -> PyResult<Py<PyResilienceAction>> {
    let m = py.import("protocore._native.contracts.resilience")?;
    let cls = m.getattr("ResilienceAction")?;
    Ok(cls
        .getattr(inner.as_str())?
        .cast::<PyResilienceAction>()?
        .clone()
        .unbind())
}

#[pyclass(name = "ResilienceDecision", module = "protocore.contracts.resilience")]
#[derive(Clone)]
struct PyResilienceDecision {
    inner: ResilienceDecision,
}

#[pymethods]
impl PyResilienceDecision {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let value = kwargs_to_value(kwargs)?;
        let inner: ResilienceDecision =
            load_value(value).map_err(|e| ve(py, "ResilienceDecision", e))?;
        inner.validate().map_err(|e| ve(py, "ResilienceDecision", e))?;
        Ok(Self { inner })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ResilienceDecision"))
    }

    #[getter]
    fn error_class(&self, py: Python<'_>) -> PyResult<Py<PyResilienceErrorClass>> {
        intern_error_class(py, self.inner.error_class)
    }
    #[getter]
    fn action(&self, py: Python<'_>) -> PyResult<Py<PyResilienceAction>> {
        intern_action(py, self.inner.action)
    }
    #[getter]
    fn retryable(&self) -> bool {
        self.inner.retryable
    }
    #[getter]
    fn backoff_seconds(&self) -> f64 {
        self.inner.backoff_seconds
    }
    #[getter]
    fn finalization_recommended(&self) -> bool {
        self.inner.finalization_recommended
    }
    #[getter]
    fn reason_detail(&self) -> String {
        self.inner.reason_detail.clone()
    }

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ResilienceDecision =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "ResilienceDecision", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "ResilienceDecision", e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ResilienceDecision =
            load_json(text).map_err(|e| ve(cls.py(), "ResilienceDecision", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "ResilienceDecision", e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(name = "RetryBudgetState", module = "protocore.contracts.resilience")]
#[derive(Clone)]
struct PyRetryBudgetState {
    inner: RetryBudgetState,
}

#[pymethods]
impl PyRetryBudgetState {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: RetryBudgetState =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "RetryBudgetState", e))?;
        inner.validate().map_err(|e| ve(py, "RetryBudgetState", e))?;
        Ok(Self { inner })
    }

    #[getter]
    fn tokens(&self) -> f64 {
        self.inner.tokens
    }
    #[setter]
    fn set_tokens(&mut self, value: f64) {
        self.inner.tokens = value;
    }
    #[getter]
    fn max_tokens(&self) -> f64 {
        self.inner.max_tokens
    }
    #[setter]
    fn set_max_tokens(&mut self, py: Python<'_>, value: f64) -> PyResult<()> {
        let mut next = self.inner.clone();
        next.max_tokens = value;
        next.validate().map_err(|e| ve(py, "RetryBudgetState", e))?;
        self.inner = next;
        Ok(())
    }
    #[getter]
    fn token_ratio(&self) -> f64 {
        self.inner.token_ratio
    }
    #[setter]
    fn set_token_ratio(&mut self, py: Python<'_>, value: f64) -> PyResult<()> {
        let mut next = self.inner.clone();
        next.token_ratio = value;
        next.validate().map_err(|e| ve(py, "RetryBudgetState", e))?;
        self.inner = next;
        Ok(())
    }
    #[getter]
    fn suppress_below_ratio(&self) -> f64 {
        self.inner.suppress_below_ratio
    }
    #[setter]
    fn set_suppress_below_ratio(&mut self, py: Python<'_>, value: f64) -> PyResult<()> {
        let mut next = self.inner.clone();
        next.suppress_below_ratio = value;
        next.validate().map_err(|e| ve(py, "RetryBudgetState", e))?;
        self.inner = next;
        Ok(())
    }

    #[getter]
    fn suppress_threshold(&self) -> f64 {
        self.inner.suppress_threshold()
    }

    fn should_suppress_retry(&self) -> bool {
        self.inner.should_suppress_retry()
    }
    fn consume_retry(&mut self) {
        self.inner.consume_retry();
    }
    fn deposit_success(&mut self) {
        self.inner.deposit_success();
    }

    #[classmethod]
    #[pyo3(signature = (*, max_tokens, token_ratio, suppress_below_ratio))]
    fn full(
        cls: &Bound<'_, PyType>,
        max_tokens: f64,
        token_ratio: f64,
        suppress_below_ratio: f64,
    ) -> PyResult<Py<Self>> {
        let inner = RetryBudgetState::full(max_tokens, token_ratio, suppress_below_ratio)
            .map_err(|e| ve(cls.py(), "RetryBudgetState", e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: RetryBudgetState =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "RetryBudgetState", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "RetryBudgetState", e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
}

#[pyclass(name = "TransportCallSpec", module = "protocore.contracts.resilience")]
#[derive(Clone)]
struct PyTransportCallSpec {
    inner: TransportCallSpec,
}

#[pymethods]
impl PyTransportCallSpec {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: TransportCallSpec =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "TransportCallSpec", e))?;
        inner.validate().map_err(|e| ve(py, "TransportCallSpec", e))?;
        Ok(Self { inner })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "TransportCallSpec"))
    }

    #[getter]
    fn host_key(&self) -> String {
        self.inner.host_key.clone()
    }
    #[getter]
    fn tool(&self) -> String {
        self.inner.tool.clone()
    }
    #[getter]
    fn method(&self) -> String {
        self.inner.method.clone()
    }
    #[getter]
    fn method_class(&self) -> String {
        self.inner.method_class.clone()
    }
    #[getter]
    fn idempotent(&self) -> bool {
        self.inner.idempotent
    }
    #[getter]
    fn timeout_ms(&self) -> i64 {
        self.inner.timeout_ms
    }
    #[getter]
    fn extra(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.extra)?)
    }

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: TransportCallSpec =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), "TransportCallSpec", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "TransportCallSpec", e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = crate::compat::register_submodule(
        parent,
        "resilience",
        "protocore._native.contracts.resilience",
    )?;
    m.add_class::<PyResilienceErrorClass>()?;
    m.add_class::<PyResilienceAction>()?;
    m.add_class::<PyResilienceDecision>()?;
    m.add_class::<PyRetryBudgetState>()?;
    m.add_class::<PyTransportCallSpec>()?;

    let err_cls = m.getattr("ResilienceErrorClass")?;
    for inner in ResilienceErrorClass::ALL {
        err_cls.setattr(
            inner.as_str(),
            Py::new(py, PyResilienceErrorClass { inner })?,
        )?;
    }
    let act_cls = m.getattr("ResilienceAction")?;
    for inner in ResilienceAction::ALL {
        act_cls.setattr(inner.as_str(), Py::new(py, PyResilienceAction { inner })?)?;
    }

    let mut retryable = Vec::new();
    for inner in RETRYABLE_ERROR_CLASSES {
        retryable.push(err_cls.getattr(inner.as_str())?);
    }
    m.add("RETRYABLE_ERROR_CLASSES", PyFrozenSet::new(py, retryable)?)?;
    Ok(())
}
