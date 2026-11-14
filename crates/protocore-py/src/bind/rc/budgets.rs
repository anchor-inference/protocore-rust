// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.context.budgets`: `TokenBudgets` and `derive_budgets`.
//!
//! The reference's `TokenBudgets` is a frozen, slotted dataclass: built by
//! keyword or position, compared and hashed by its fields in order, written
//! out as `TokenBudgets(max_context=..., ...)`, and an assignment raises
//! `dataclasses.FrozenInstanceError`. This class answers the same.

use pyo3::prelude::*;

use crate::bind::leaves::slotted_frozen_error;
use pyo3::types::{PyDict, PyModule, PyTuple};

use protocore::runtime::context::budgets::{TokenBudgets, derive_budgets as derive};

/// The fields, in declaration order.
const FIELDS: [&str; 12] = [
    "max_context",
    "compaction_trigger_tokens",
    "configured_trigger_tokens",
    "trigger_limited_by",
    "compaction_emergency_tokens",
    "tool_result_truncation_threshold",
    "system_prompt_max_tokens",
    "skill_index_budget_tokens",
    "loaded_skills_budget_tokens",
    "tool_definitions_budget_tokens",
    "user_context_budget_tokens",
    "history_budget_tokens",
];

#[pyclass(
    frozen,
    name = "TokenBudgets",
    module = "protocore.runtime.context.budgets"
)]
pub(crate) struct PyTokenBudgets {
    inner: TokenBudgets,
}

impl PyTokenBudgets {
    /// The budgets, for the native code of another area.
    #[allow(dead_code)]
    pub(crate) fn budgets(&self) -> &TokenBudgets {
        &self.inner
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let b = &self.inner;
        let items: Vec<Py<PyAny>> = vec![
            b.max_context.into_pyobject(py)?.into_any().unbind(),
            b.compaction_trigger_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.configured_trigger_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.trigger_limited_by
                .as_str()
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.compaction_emergency_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.tool_result_truncation_threshold
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.system_prompt_max_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.skill_index_budget_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.loaded_skills_budget_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.tool_definitions_budget_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.user_context_budget_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            b.history_budget_tokens
                .into_pyobject(py)?
                .into_any()
                .unbind(),
        ];
        PyTuple::new(py, items)
    }
}

fn missing(py: Python<'_>, names: &[&str]) -> PyErr {
    let quoted: Vec<String> = names.iter().map(|n| format!("'{n}'")).collect();
    let listed = match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => quoted.join(""),
    };
    let _ = py;
    pyo3::exceptions::PyTypeError::new_err(format!(
        "TokenBudgets.__init__() missing {} required positional argument{}: {listed}",
        names.len(),
        if names.len() == 1 { "" } else { "s" }
    ))
}

#[pymethods]
impl PyTokenBudgets {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        crate::types::interpreter::check_method_call(
            py,
            "TokenBudgets.__init__",
            "self, max_context, compaction_trigger_tokens, configured_trigger_tokens, \
             trigger_limited_by, compaction_emergency_tokens, tool_result_truncation_threshold, \
             system_prompt_max_tokens, skill_index_budget_tokens, loaded_skills_budget_tokens, \
             tool_definitions_budget_tokens, user_context_budget_tokens, history_budget_tokens",
            args,
            kwargs,
        )?;
        if args.len() > FIELDS.len() {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "TokenBudgets.__init__() takes {} positional arguments but {} were given",
                FIELDS.len() + 1,
                args.len() + 1
            )));
        }
        let mut given: Vec<Option<Bound<'_, PyAny>>> = vec![None; FIELDS.len()];
        for (index, value) in args.iter().enumerate() {
            given[index] = Some(value);
        }
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                let name: String = key.extract()?;
                let Some(index) = FIELDS.iter().position(|field| *field == name) else {
                    return Err(crate::types::interpreter::unexpected_keyword(
                        key.py(),
                        "TokenBudgets.__init__",
                        std::iter::once("self").chain(FIELDS.iter().copied()),
                        &name,
                    ));
                };
                if given[index].is_some() {
                    return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                        "TokenBudgets.__init__() got multiple values for argument '{name}'"
                    )));
                }
                given[index] = Some(value);
            }
        }
        let absent: Vec<&str> = FIELDS
            .iter()
            .zip(&given)
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| *name)
            .collect();
        if !absent.is_empty() {
            return Err(missing(py, &absent));
        }
        let int = |index: usize| -> PyResult<i64> {
            given[index].as_ref().map_or(Ok(0), |v| v.extract())
        };
        Ok(Self {
            inner: TokenBudgets {
                max_context: int(0)?,
                compaction_trigger_tokens: int(1)?,
                configured_trigger_tokens: int(2)?,
                trigger_limited_by: given[3]
                    .as_ref()
                    .map_or(Ok(String::new()), |v| v.extract())?,
                compaction_emergency_tokens: int(4)?,
                tool_result_truncation_threshold: int(5)?,
                system_prompt_max_tokens: int(6)?,
                skill_index_budget_tokens: int(7)?,
                loaded_skills_budget_tokens: int(8)?,
                tool_definitions_budget_tokens: int(9)?,
                user_context_budget_tokens: int(10)?,
                history_budget_tokens: int(11)?,
            },
        })
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, FIELDS)?.unbind())
    }

    #[classattr]
    fn __slots__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, FIELDS)?.unbind())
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
    fn configured_trigger_tokens(&self) -> i64 {
        self.inner.configured_trigger_tokens
    }
    #[getter]
    fn trigger_limited_by(&self) -> &str {
        &self.inner.trigger_limited_by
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

    /// Sum of all fixed-overhead layers (system + skills + tools + user_ctx).
    #[getter]
    fn fixed_overhead_tokens(&self) -> i64 {
        self.inner.fixed_overhead_tokens()
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "TokenBudgets",
            name,
            &FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "TokenBudgets",
            name,
            &FIELDS,
            true,
        ))
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        match other.cast::<Self>() {
            Ok(other) => Ok(
                pyo3::types::PyBool::new(py, self.inner == other.get().inner)
                    .to_owned()
                    .into_any()
                    .unbind(),
            ),
            Err(_) => Ok(py.NotImplemented()),
        }
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.values(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let values = self.values(py)?;
        let mut parts = Vec::with_capacity(FIELDS.len());
        for (name, value) in FIELDS.iter().zip(values.iter()) {
            parts.push(format!("{name}={}", value.repr()?));
        }
        Ok(format!("TokenBudgets({})", parts.join(", ")))
    }

    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<(Py<PyAny>, Py<PyTuple>)> {
        let py = slf.py();
        Ok((
            slf.get_type().into_any().unbind(),
            slf.get().values(py)?.unbind(),
        ))
    }

    fn __copy__(slf: &Bound<'_, Self>) -> Py<Self> {
        slf.clone().unbind()
    }

    #[pyo3(signature = (memo=None))]
    fn __deepcopy__(slf: &Bound<'_, Self>, memo: Option<Bound<'_, PyAny>>) -> Py<Self> {
        let _ = memo;
        slf.clone().unbind()
    }
}

/// Compute `TokenBudgets` from an RC snapshot.
#[pyfunction]
fn derive_budgets(rc: &Bound<'_, PyAny>) -> PyResult<PyTokenBudgets> {
    let snapshot = crate::types::runtime_constants::snapshot_of(rc)?;
    Ok(PyTokenBudgets {
        inner: derive(&snapshot),
    })
}

pub(super) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    let module = crate::surface::namespace::module(rs, "protocore.runtime.context.budgets")?;
    module.add("TokenBudgets", py.get_type::<PyTokenBudgets>())?;
    module.add_function(wrap_pyfunction!(derive_budgets, &module)?)?;
    Ok(())
}
