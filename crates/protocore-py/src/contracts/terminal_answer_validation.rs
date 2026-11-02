// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyType};

use protocore::contracts::terminal_answer_validation::{
    ALL_RULE_KINDS, RULE_KIND_NO_DIRECTORY_REFS, RULE_KIND_NO_PSEUDO_REFS,
    RULE_KIND_OUTCOME_ALLOWED_OUTCOMES, RULE_KIND_OUTCOME_BLOCKED_REFS,
    RULE_KIND_OUTCOME_REQUIRED_REFS, RULE_KIND_REQUIRE_OBSERVED_ONLY, TerminalAnswerRefRule,
    TerminalAnswerValidationResult, TerminalAnswerValidationSpec,
};

use crate::compat::{
    GivenFields, dump_value, forbid_extra, forbid_unknown_value_keys, frozen_error, json_to_py,
    kwargs_to_value, load_json, load_value, py_to_value, pydantic_validation_error,
};

const RULE_KEYS: &[&str] = &[
    "name",
    "description",
    "kind",
    "applies_to_outcomes",
    "blocked_prefixes",
    "required_prefixes",
    "blocked_substrings",
    "allowed_outcomes",
];
const SPEC_KEYS: &[&str] = &["rules", "applies_to_outcomes", "metadata"];
const RESULT_KEYS: &[&str] = &["valid", "violations"];

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

#[pyclass(
    subclass,
    name = "TerminalAnswerRefRule",
    module = "protocore.contracts.terminal_answer_validation"
)]
#[derive(Clone)]
struct PyTerminalAnswerRefRule {
    inner: TerminalAnswerRefRule,
    given: GivenFields,
}

#[pymethods]
impl PyTerminalAnswerRefRule {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "TerminalAnswerRefRule", kwargs, RULE_KEYS)?;
        let inner: TerminalAnswerRefRule =
            load_value(kwargs_to_value(kwargs)?).map_err(|e| ve(py, "TerminalAnswerRefRule", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "TerminalAnswerRefRule"))
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }
    #[getter]
    fn kind(&self) -> String {
        self.inner.kind.clone()
    }
    #[getter]
    fn applies_to_outcomes(&self) -> Vec<String> {
        self.inner.applies_to_outcomes.clone()
    }
    #[getter]
    fn blocked_prefixes(&self) -> Vec<String> {
        self.inner.blocked_prefixes.clone()
    }
    #[getter]
    fn required_prefixes(&self) -> Vec<String> {
        self.inner.required_prefixes.clone()
    }
    #[getter]
    fn blocked_substrings(&self) -> Vec<String> {
        self.inner.blocked_substrings.clone()
    }
    #[getter]
    fn allowed_outcomes(&self) -> Vec<String> {
        self.inner.allowed_outcomes.clone()
    }
    fn applies_to(&self, outcome: &str) -> bool {
        self.inner.applies_to(outcome)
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
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "TerminalAnswerRefRule", &value, RULE_KEYS)?;
        let inner: TerminalAnswerRefRule =
            load_value(value).map_err(|e| ve(cls.py(), "TerminalAnswerRefRule", e))?;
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
        let inner: TerminalAnswerRefRule =
            load_json(text).map_err(|e| ve(cls.py(), "TerminalAnswerRefRule", e))?;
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
    name = "TerminalAnswerValidationSpec",
    module = "protocore.contracts.terminal_answer_validation"
)]
#[derive(Clone)]
pub(crate) struct PyTerminalAnswerValidationSpec {
    inner: TerminalAnswerValidationSpec,
    given: GivenFields,
}

pub(crate) fn wrap_spec(
    py: Python<'_>,
    inner: TerminalAnswerValidationSpec,
) -> PyResult<Py<PyTerminalAnswerValidationSpec>> {
    Py::new(
        py,
        PyTerminalAnswerValidationSpec {
            inner,
            given: GivenFields::unrecorded(),
        },
    )
}

#[pymethods]
impl PyTerminalAnswerValidationSpec {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "TerminalAnswerValidationSpec", kwargs, SPEC_KEYS)?;
        let inner: TerminalAnswerValidationSpec = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| ve(py, "TerminalAnswerValidationSpec", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "TerminalAnswerValidationSpec"))
    }
    #[getter]
    fn rules(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyTerminalAnswerRefRule>> = self
            .inner
            .rules
            .iter()
            .map(|r| {
                Py::new(
                    py,
                    PyTerminalAnswerRefRule {
                        inner: r.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn applies_to_outcomes(&self) -> Vec<String> {
        self.inner.applies_to_outcomes.clone()
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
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
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(cls.py(), "TerminalAnswerValidationSpec", &value, SPEC_KEYS)?;
        let inner: TerminalAnswerValidationSpec =
            load_value(value).map_err(|e| ve(cls.py(), "TerminalAnswerValidationSpec", e))?;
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
        let inner: TerminalAnswerValidationSpec =
            load_json(text).map_err(|e| ve(cls.py(), "TerminalAnswerValidationSpec", e))?;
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
    name = "TerminalAnswerValidationResult",
    module = "protocore.contracts.terminal_answer_validation"
)]
#[derive(Clone)]
struct PyTerminalAnswerValidationResult {
    inner: TerminalAnswerValidationResult,
    given: GivenFields,
}

#[pymethods]
impl PyTerminalAnswerValidationResult {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "TerminalAnswerValidationResult", kwargs, RESULT_KEYS)?;
        let inner: TerminalAnswerValidationResult = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| ve(py, "TerminalAnswerValidationResult", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    #[getter]
    fn valid(&self) -> bool {
        self.inner.valid
    }
    #[getter]
    fn violations(&self) -> Vec<String> {
        self.inner.violations.clone()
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
        let value = py_to_value(&obj)?;
        forbid_unknown_value_keys(
            cls.py(),
            "TerminalAnswerValidationResult",
            &value,
            RESULT_KEYS,
        )?;
        let inner: TerminalAnswerValidationResult =
            load_value(value).map_err(|e| ve(cls.py(), "TerminalAnswerValidationResult", e))?;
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
    let py = parent.py();
    let m = crate::compat::register_submodule(
        parent,
        "terminal_answer_validation",
        "protocore._native.contracts.terminal_answer_validation",
    )?;
    m.add("RULE_KIND_NO_DIRECTORY_REFS", RULE_KIND_NO_DIRECTORY_REFS)?;
    m.add("RULE_KIND_NO_PSEUDO_REFS", RULE_KIND_NO_PSEUDO_REFS)?;
    m.add(
        "RULE_KIND_REQUIRE_OBSERVED_ONLY",
        RULE_KIND_REQUIRE_OBSERVED_ONLY,
    )?;
    m.add(
        "RULE_KIND_OUTCOME_BLOCKED_REFS",
        RULE_KIND_OUTCOME_BLOCKED_REFS,
    )?;
    m.add(
        "RULE_KIND_OUTCOME_REQUIRED_REFS",
        RULE_KIND_OUTCOME_REQUIRED_REFS,
    )?;
    m.add(
        "RULE_KIND_OUTCOME_ALLOWED_OUTCOMES",
        RULE_KIND_OUTCOME_ALLOWED_OUTCOMES,
    )?;
    m.add(
        "ALL_RULE_KINDS",
        PyFrozenSet::new(py, ALL_RULE_KINDS.iter().copied())?,
    )?;
    m.add_class::<PyTerminalAnswerRefRule>()?;
    m.add_class::<PyTerminalAnswerValidationSpec>()?;
    m.add_class::<PyTerminalAnswerValidationResult>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyTerminalAnswerRefRule, "TerminalAnswerRefRule");
crate::model_class_copy!(
    PyTerminalAnswerRefRule,
    "TerminalAnswerRefRule",
    TerminalAnswerRefRule
);
crate::model_class_meta!(
    PyTerminalAnswerValidationResult,
    "TerminalAnswerValidationResult"
);
crate::model_class_copy!(
    PyTerminalAnswerValidationResult,
    "TerminalAnswerValidationResult",
    TerminalAnswerValidationResult
);
crate::model_class_validate_json!(
    PyTerminalAnswerValidationResult,
    "TerminalAnswerValidationResult",
    TerminalAnswerValidationResult
);
crate::model_class_meta!(
    PyTerminalAnswerValidationSpec,
    "TerminalAnswerValidationSpec"
);
crate::model_class_copy!(
    PyTerminalAnswerValidationSpec,
    "TerminalAnswerValidationSpec",
    TerminalAnswerValidationSpec
);
