// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyTuple};

use protocore::runtime::context::budgets::{self, TokenBudgets};

use crate::compat::{
    dump_json, load_value, merge_args_kwargs, py_to_value, pydantic_validation_error,
};
use crate::contracts::runtime_constants::snapshot_from_py;

const FIELDS: &[&str] = &[
    "max_context",
    "compaction_trigger_tokens",
    "compaction_emergency_tokens",
    "tool_result_truncation_threshold",
    "system_prompt_max_tokens",
    "skill_index_budget_tokens",
    "loaded_skills_budget_tokens",
    "tool_definitions_budget_tokens",
    "user_context_budget_tokens",
    "history_budget_tokens",
];

/// Refuse an assignment the way a frozen dataclass refuses one.
///
/// The reference implementation declares this as a frozen dataclass, so a
/// caller catches `dataclasses.FrozenInstanceError`. That class derives from
/// `AttributeError`, but catching the parent is not the same as catching it, so
/// the real class is raised rather than its base.
fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

#[pyclass(
    frozen,
    subclass,
    name = "TokenBudgets",
    module = "protocore.runtime.context.budgets"
)]
#[derive(Clone)]
pub(crate) struct PyTokenBudgets {
    inner: TokenBudgets,
}

#[pymethods]
impl PyTokenBudgets {
    /// The fields a frozen dataclass publishes.
    ///
    /// The reference declares this as one, so a caller reads the field names
    /// off the class rather than guessing them, and a generic reader of a
    /// dataclass finds what to read.
    #[classattr]
    fn __dataclass_fields__(py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for name in FIELDS {
            out.set_item(name, py.None())?;
        }
        Ok(out.into_any().unbind())
    }

    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let merged = merge_args_kwargs(py, "TokenBudgets", FIELDS, args, kwargs)?;
        let inner: TokenBudgets = load_value(py_to_value(merged.as_any())?)
            .map_err(|e| pydantic_validation_error(py, "TokenBudgets", &e))?;
        Ok(Self { inner })
    }

    #[getter]
    fn max_context(&self) -> i64 {
        self.inner.max_context
    }

    #[getter]
    fn compaction_trigger_tokens(&self) -> i64 {
        self.inner.compaction_trigger_tokens
    }

    #[getter]
    fn compaction_emergency_tokens(&self) -> i64 {
        self.inner.compaction_emergency_tokens
    }

    #[getter]
    fn tool_result_truncation_threshold(&self) -> i64 {
        self.inner.tool_result_truncation_threshold
    }

    #[getter]
    fn system_prompt_max_tokens(&self) -> i64 {
        self.inner.system_prompt_max_tokens
    }

    #[getter]
    fn skill_index_budget_tokens(&self) -> i64 {
        self.inner.skill_index_budget_tokens
    }

    #[getter]
    fn loaded_skills_budget_tokens(&self) -> i64 {
        self.inner.loaded_skills_budget_tokens
    }

    #[getter]
    fn tool_definitions_budget_tokens(&self) -> i64 {
        self.inner.tool_definitions_budget_tokens
    }

    #[getter]
    fn user_context_budget_tokens(&self) -> i64 {
        self.inner.user_context_budget_tokens
    }

    #[getter]
    fn history_budget_tokens(&self) -> i64 {
        self.inner.history_budget_tokens
    }

    /// Sum of every fixed-overhead layer: system, skills, tools, user context.
    #[getter]
    fn fixed_overhead_tokens(&self) -> i64 {
        self.inner.fixed_overhead_tokens()
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> PyResult<isize> {
        let payload = dump_json(&self.inner)?;
        Ok(payload.as_bytes().iter().fold(0isize, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(*b as isize)
        }))
    }

    fn __repr__(&self) -> String {
        let values = [
            self.inner.max_context,
            self.inner.compaction_trigger_tokens,
            self.inner.compaction_emergency_tokens,
            self.inner.tool_result_truncation_threshold,
            self.inner.system_prompt_max_tokens,
            self.inner.skill_index_budget_tokens,
            self.inner.loaded_skills_budget_tokens,
            self.inner.tool_definitions_budget_tokens,
            self.inner.user_context_budget_tokens,
            self.inner.history_budget_tokens,
        ];
        let body: Vec<String> = FIELDS
            .iter()
            .zip(values)
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        format!("TokenBudgets({})", body.join(", "))
    }
}

/// Hand a derived budget set back as the native class.
pub(crate) fn wrap_token_budgets(
    py: Python<'_>,
    inner: TokenBudgets,
) -> PyResult<Py<PyTokenBudgets>> {
    Py::new(py, PyTokenBudgets { inner })
}

/// Compute the per-layer token budgets a snapshot implies.
#[pyfunction]
#[pyo3(name = "derive_budgets")]
fn derive_budgets_py(py: Python<'_>, rc: Bound<'_, PyAny>) -> PyResult<Py<PyTokenBudgets>> {
    let snapshot = snapshot_from_py(&rc)?;
    Py::new(
        py,
        PyTokenBudgets {
            inner: budgets::derive_budgets(&snapshot),
        },
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "budgets",
        "protocore._native.runtime.context.budgets",
    )?;
    m.add_class::<PyTokenBudgets>()?;
    m.add_function(wrap_pyfunction!(derive_budgets_py, &m)?)?;
    Ok(())
}
