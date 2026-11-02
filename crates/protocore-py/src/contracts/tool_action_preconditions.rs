// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyType};

use protocore::contracts::tool_action_preconditions::{
    ALL_PREDICATE_KINDS, PREDICATE_KIND_ARGS_MATCH, PREDICATE_KIND_DOC_OBSERVED,
    PREDICATE_KIND_REF_OBSERVED, ToolActionPreconditionPredicate, ToolActionPreconditionResult,
    ToolActionPreconditionRule, ToolActionPreconditionSpec,
};

use crate::compat::{
    GivenFields, dump_value, forbid_extra, forbid_unknown_value_keys, frozen_error, json_to_py,
    kwargs_to_value, load_json, load_value, py_to_value, pydantic_validation_error,
};

const PREDICATE_KEYS: &[&str] = &[
    "name",
    "description",
    "kind",
    "args_match_patterns",
    "required_observed_refs",
];
const RULE_KEYS: &[&str] = &[
    "name",
    "description",
    "tool_name",
    "args_pattern",
    "predicates",
    "repair_message",
    "mode_override",
];
const SPEC_KEYS: &[&str] = &["rules", "metadata"];
const RESULT_KEYS: &[&str] = &["allowed", "violations", "rule_name", "effective_mode"];

fn ve(py: Python<'_>, title: &str, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, title, &msg.to_string())
}

#[pyclass(
    subclass,
    name = "ToolActionPreconditionPredicate",
    module = "protocore.contracts.tool_action_preconditions"
)]
#[derive(Clone)]
struct PyToolActionPreconditionPredicate {
    inner: ToolActionPreconditionPredicate,
    given: GivenFields,
}

#[pymethods]
impl PyToolActionPreconditionPredicate {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(
            py,
            "ToolActionPreconditionPredicate",
            kwargs,
            PREDICATE_KEYS,
        )?;
        let inner: ToolActionPreconditionPredicate = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| ve(py, "ToolActionPreconditionPredicate", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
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
    fn args_match_patterns(&self) -> Vec<String> {
        self.inner.args_match_patterns.clone()
    }
    #[getter]
    fn required_observed_refs(&self) -> Vec<String> {
        self.inner.required_observed_refs.clone()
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
            "ToolActionPreconditionPredicate",
            &value,
            PREDICATE_KEYS,
        )?;
        let inner: ToolActionPreconditionPredicate =
            load_value(value).map_err(|e| ve(cls.py(), "ToolActionPreconditionPredicate", e))?;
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

#[pyclass(
    subclass,
    name = "ToolActionPreconditionRule",
    module = "protocore.contracts.tool_action_preconditions"
)]
#[derive(Clone)]
struct PyToolActionPreconditionRule {
    inner: ToolActionPreconditionRule,
    given: GivenFields,
}

#[pymethods]
impl PyToolActionPreconditionRule {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "ToolActionPreconditionRule", kwargs, RULE_KEYS)?;
        let inner: ToolActionPreconditionRule = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| ve(py, "ToolActionPreconditionRule", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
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
    fn tool_name(&self) -> String {
        self.inner.tool_name.clone()
    }
    #[getter]
    fn args_pattern(&self) -> String {
        self.inner.args_pattern.clone()
    }
    #[getter]
    fn predicates(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyToolActionPreconditionPredicate>> = self
            .inner
            .predicates
            .iter()
            .map(|p| {
                Py::new(
                    py,
                    PyToolActionPreconditionPredicate {
                        inner: p.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn repair_message(&self) -> String {
        self.inner.repair_message.clone()
    }
    #[getter]
    fn mode_override(&self) -> Option<String> {
        self.inner.mode_override.clone()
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
        forbid_unknown_value_keys(cls.py(), "ToolActionPreconditionRule", &value, RULE_KEYS)?;
        let inner: ToolActionPreconditionRule =
            load_value(value).map_err(|e| ve(cls.py(), "ToolActionPreconditionRule", e))?;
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

#[pyclass(
    subclass,
    name = "ToolActionPreconditionSpec",
    module = "protocore.contracts.tool_action_preconditions"
)]
#[derive(Clone)]
pub(crate) struct PyToolActionPreconditionSpec {
    inner: ToolActionPreconditionSpec,
    given: GivenFields,
}

pub(crate) fn wrap_spec(
    py: Python<'_>,
    inner: ToolActionPreconditionSpec,
) -> PyResult<Py<PyToolActionPreconditionSpec>> {
    Py::new(
        py,
        PyToolActionPreconditionSpec {
            inner,
            given: GivenFields::unrecorded(),
        },
    )
}

#[pymethods]
impl PyToolActionPreconditionSpec {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "ToolActionPreconditionSpec", kwargs, SPEC_KEYS)?;
        let inner: ToolActionPreconditionSpec = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| ve(py, "ToolActionPreconditionSpec", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ToolActionPreconditionSpec"))
    }
    #[getter]
    fn rules(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyToolActionPreconditionRule>> = self
            .inner
            .rules
            .iter()
            .map(|r| {
                Py::new(
                    py,
                    PyToolActionPreconditionRule {
                        inner: r.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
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
        forbid_unknown_value_keys(cls.py(), "ToolActionPreconditionSpec", &value, SPEC_KEYS)?;
        let inner: ToolActionPreconditionSpec =
            load_value(value).map_err(|e| ve(cls.py(), "ToolActionPreconditionSpec", e))?;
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
        let inner: ToolActionPreconditionSpec =
            load_json(text).map_err(|e| ve(cls.py(), "ToolActionPreconditionSpec", e))?;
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
    name = "ToolActionPreconditionResult",
    module = "protocore.contracts.tool_action_preconditions"
)]
#[derive(Clone)]
struct PyToolActionPreconditionResult {
    inner: ToolActionPreconditionResult,
    given: GivenFields,
}

#[pymethods]
impl PyToolActionPreconditionResult {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        forbid_extra(py, "ToolActionPreconditionResult", kwargs, RESULT_KEYS)?;
        let inner: ToolActionPreconditionResult = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| ve(py, "ToolActionPreconditionResult", e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }
    #[getter]
    fn allowed(&self) -> bool {
        self.inner.allowed
    }
    #[getter]
    fn violations(&self) -> Vec<String> {
        self.inner.violations.clone()
    }
    #[getter]
    fn rule_name(&self) -> String {
        self.inner.rule_name.clone()
    }
    #[getter]
    fn effective_mode(&self) -> String {
        self.inner.effective_mode.clone()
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
            "ToolActionPreconditionResult",
            &value,
            RESULT_KEYS,
        )?;
        let inner: ToolActionPreconditionResult =
            load_value(value).map_err(|e| ve(cls.py(), "ToolActionPreconditionResult", e))?;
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
        "tool_action_preconditions",
        "protocore._native.contracts.tool_action_preconditions",
    )?;
    m.add("PREDICATE_KIND_ARGS_MATCH", PREDICATE_KIND_ARGS_MATCH)?;
    m.add("PREDICATE_KIND_REF_OBSERVED", PREDICATE_KIND_REF_OBSERVED)?;
    m.add("PREDICATE_KIND_DOC_OBSERVED", PREDICATE_KIND_DOC_OBSERVED)?;
    m.add(
        "ALL_PREDICATE_KINDS",
        PyFrozenSet::new(py, ALL_PREDICATE_KINDS.iter().copied())?,
    )?;
    m.add_class::<PyToolActionPreconditionPredicate>()?;
    m.add_class::<PyToolActionPreconditionRule>()?;
    m.add_class::<PyToolActionPreconditionSpec>()?;
    m.add_class::<PyToolActionPreconditionResult>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(
    PyToolActionPreconditionPredicate,
    "ToolActionPreconditionPredicate"
);
crate::model_class_copy!(
    PyToolActionPreconditionPredicate,
    "ToolActionPreconditionPredicate",
    ToolActionPreconditionPredicate
);
crate::model_class_validate_json!(
    PyToolActionPreconditionPredicate,
    "ToolActionPreconditionPredicate",
    ToolActionPreconditionPredicate
);
crate::model_class_meta!(
    PyToolActionPreconditionResult,
    "ToolActionPreconditionResult"
);
crate::model_class_copy!(
    PyToolActionPreconditionResult,
    "ToolActionPreconditionResult",
    ToolActionPreconditionResult
);
crate::model_class_validate_json!(
    PyToolActionPreconditionResult,
    "ToolActionPreconditionResult",
    ToolActionPreconditionResult
);
crate::model_class_meta!(PyToolActionPreconditionRule, "ToolActionPreconditionRule");
crate::model_class_copy!(
    PyToolActionPreconditionRule,
    "ToolActionPreconditionRule",
    ToolActionPreconditionRule
);
crate::model_class_validate_json!(
    PyToolActionPreconditionRule,
    "ToolActionPreconditionRule",
    ToolActionPreconditionRule
);
crate::model_class_meta!(PyToolActionPreconditionSpec, "ToolActionPreconditionSpec");
crate::model_class_copy!(
    PyToolActionPreconditionSpec,
    "ToolActionPreconditionSpec",
    ToolActionPreconditionSpec
);
