// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::resilience::{
    ResilienceAction, ResilienceDecision, ResilienceErrorClass, RetryBudgetState, TransportCallSpec,
};

use serde_json::Value;

use crate::compat::{
    GivenFields, dump_value, frozen_error, json_to_py, kwargs_to_value, load_json, load_value,
    py_to_value, pydantic_validation_error,
};

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

/// Resolve an interned member of one of the facade's ``StrEnum`` classes.
///
/// The facade is imported at call time rather than at module load: the native
/// module is built first and the facade is what imports it.
fn facade_enum_member(py: Python<'_>, class_name: &str, member: &str) -> PyResult<Py<PyAny>> {
    let facade = py.import("protocore.contracts.resilience")?;
    Ok(facade.getattr(class_name)?.getattr(member)?.unbind())
}

fn intern_error_class(py: Python<'_>, inner: ResilienceErrorClass) -> PyResult<Py<PyAny>> {
    facade_enum_member(py, "ResilienceErrorClass", inner.as_str())
}

fn intern_action(py: Python<'_>, inner: ResilienceAction) -> PyResult<Py<PyAny>> {
    facade_enum_member(py, "ResilienceAction", inner.as_str())
}

#[pyclass(
    subclass,
    name = "ResilienceDecision",
    module = "protocore.contracts.resilience"
)]
#[derive(Clone)]
struct PyResilienceDecision {
    inner: ResilienceDecision,
    given: GivenFields,
}

#[pymethods]
impl PyResilienceDecision {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let value = kwargs_to_value(kwargs)?;
        let inner: ResilienceDecision =
            load_value(value).map_err(|e| ve(py, "ResilienceDecision", e))?;
        inner
            .validate()
            .map_err(|e| ve(py, "ResilienceDecision", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ResilienceDecision"))
    }

    #[getter]
    fn error_class(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_error_class(py, self.inner.error_class)
    }
    #[getter]
    fn action(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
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

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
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
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ResilienceDecision =
            load_json(text).map_err(|e| ve(cls.py(), "ResilienceDecision", e))?;
        inner
            .validate()
            .map_err(|e| ve(cls.py(), "ResilienceDecision", e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    subclass,
    name = "RetryBudgetState",
    module = "protocore.contracts.resilience"
)]
#[derive(Clone)]
struct PyRetryBudgetState {
    inner: RetryBudgetState,
    given: GivenFields,
}

#[pymethods]
impl PyRetryBudgetState {
    /// Two of these are equal when their content is, the way the reference
    /// compares a record rather than an address.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(crate::compat::dump_value(&self.inner)?
            == crate::compat::dump_value(&own.borrow().inner)?)
    }

    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: RetryBudgetState =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "RetryBudgetState", e))?;
        inner
            .validate()
            .map_err(|e| ve(py, "RetryBudgetState", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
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
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::unrecorded(),
            },
        )?)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    /// An independent bucket carrying the same counts.
    ///
    /// This one is not frozen — a bucket is spent and refilled in place — so a
    /// caller that wants to look at it without racing the loop that owns it
    /// takes a copy first.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut inner = self.inner.clone();
        if let Some(update) = update {
            let mut value = dump_value(&inner)?;
            if let (Value::Object(base), Value::Object(over)) =
                (&mut value, py_to_value(update.as_any())?)
            {
                for (key, held) in over {
                    base.insert(key, held);
                }
            }
            inner = load_value(value).map_err(|e| ve(py, "RetryBudgetState", e))?;
        }
        Ok(Py::new(
            py,
            Self {
                inner,
                given: self.given.with(update)?,
            },
        )?)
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
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
}

/// Hand a decision back as the class this module publishes.
pub(crate) fn wrap_decision(py: Python<'_>, inner: ResilienceDecision) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyResilienceDecision {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

#[pyclass(
    subclass,
    name = "TransportCallSpec",
    module = "protocore.contracts.resilience"
)]
#[derive(Clone)]
struct PyTransportCallSpec {
    inner: TransportCallSpec,
    given: GivenFields,
}

#[pymethods]
impl PyTransportCallSpec {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: TransportCallSpec =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "TransportCallSpec", e))?;
        inner
            .validate()
            .map_err(|e| ve(py, "TransportCallSpec", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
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

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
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
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "resilience",
        "protocore._native.contracts.resilience",
    )?;
    m.add_class::<PyResilienceDecision>()?;
    m.add_class::<PyRetryBudgetState>()?;
    m.add_class::<PyTransportCallSpec>()?;

    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyResilienceDecision, "ResilienceDecision");
crate::model_class_copy!(
    PyResilienceDecision,
    "ResilienceDecision",
    ResilienceDecision
);
crate::model_class_meta!(PyRetryBudgetState, "RetryBudgetState");
crate::model_class_validate_json!(PyRetryBudgetState, "RetryBudgetState", RetryBudgetState);
crate::model_class_meta!(PyTransportCallSpec, "TransportCallSpec");
crate::model_class_copy!(PyTransportCallSpec, "TransportCallSpec", TransportCallSpec);
crate::model_class_validate_json!(PyTransportCallSpec, "TransportCallSpec", TransportCallSpec);
