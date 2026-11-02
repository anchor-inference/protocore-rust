// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyModule, PySet, PyType};

use protocore::contracts::tool_registry::{
    TOOL_VISIBILITY_POLICY_METADATA_KEY, ToolVisibilityPolicy, policy_admits,
};

use crate::compat::{
    GivenFields, frozen_error, kwargs_to_value, load_value, py_to_value, pydantic_validation_error,
    register_submodule,
};

fn ve(py: Python<'_>, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, "ToolVisibilityPolicy", &msg.to_string())
}

fn set_from_py(obj: Option<Bound<'_, PyAny>>) -> PyResult<std::collections::HashSet<String>> {
    let Some(obj) = obj else {
        return Ok(Default::default());
    };
    if obj.is_none() {
        return Ok(Default::default());
    }
    let mut out = std::collections::HashSet::new();
    for item in obj.try_iter()? {
        out.insert(item?.extract()?);
    }
    Ok(out)
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolVisibilityPolicy",
    module = "protocore.contracts.tool_registry"
)]
#[derive(Clone)]
struct PyToolVisibilityPolicy {
    inner: ToolVisibilityPolicy,
    given: GivenFields,
}

#[pymethods]
impl PyToolVisibilityPolicy {
    #[new]
    #[pyo3(signature = (visible=None, blocked=None, pinned=None, forced_pinned=None, **kwargs))]
    fn new(
        py: Python<'_>,
        visible: Option<Bound<'_, PyAny>>,
        blocked: Option<Bound<'_, PyAny>>,
        pinned: Option<Bound<'_, PyAny>>,
        forced_pinned: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("visible", &visible),
                ("blocked", &blocked),
                ("pinned", &pinned),
                ("forced_pinned", &forced_pinned),
            ],
            kwargs,
        )?;

        let _ = kwargs;
        let _ = py;
        Ok(Self {
            inner: ToolVisibilityPolicy {
                visible: set_from_py(visible)?,
                blocked: set_from_py(blocked)?,
                pinned: set_from_py(pinned)?,
                forced_pinned: set_from_py(forced_pinned)?,
            },
            given,
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ToolVisibilityPolicy"))
    }
    #[getter]
    fn visible(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.visible.iter().cloned())?
            .unbind()
            .into_any())
    }
    #[getter]
    fn blocked(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.blocked.iter().cloned())?
            .unbind()
            .into_any())
    }
    #[getter]
    fn pinned(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.pinned.iter().cloned())?
            .unbind()
            .into_any())
    }
    /// The pins nothing can lift, in the container the field declares: a
    /// frozen set, which is what makes them the ones a caller cannot edit
    /// away.
    #[getter]
    fn forced_pinned(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyFrozenSet::new(py, self.inner.forced_pinned.iter())?
            .unbind()
            .into_any())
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
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        if let Ok(fields) = obj.cast::<PyDict>() {
            return Ok(Py::new(
                py,
                Self {
                    inner: ToolVisibilityPolicy {
                        visible: set_from_py(fields.get_item("visible")?)?,
                        blocked: set_from_py(fields.get_item("blocked")?)?,
                        pinned: set_from_py(fields.get_item("pinned")?)?,
                        forced_pinned: set_from_py(fields.get_item("forced_pinned")?)?,
                    },
                    given: GivenFields::from_py(&obj)?,
                },
            )?);
        }
        let inner: ToolVisibilityPolicy = load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ToolVisibilityPolicy =
            crate::compat::load_json(text).map_err(|e| ve(cls.py(), e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

/// Read a visibility policy off whatever the caller passed.
///
/// The native class is taken as it is; a mapping is validated the way
/// `model_validate` would validate it, so a host that keeps its policy as
/// plain data still works.
pub(crate) fn policy_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ToolVisibilityPolicy> {
    if obj.is_none() {
        return Ok(ToolVisibilityPolicy::default());
    }
    if let Ok(own) = obj.cast::<PyToolVisibilityPolicy>() {
        return Ok(own.get().inner.clone());
    }
    load_value(py_to_value(obj)?).map_err(|e| ve(obj.py(), e))
}

/// Hand a visibility policy back as the native class.
pub(crate) fn wrap_policy(py: Python<'_>, inner: ToolVisibilityPolicy) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyToolVisibilityPolicy {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// The policy object a holder reads back, given what it was handed.
///
/// A caller that hands over a policy reads that same object back; anything else
/// was read into a value, and the value is answered with a policy built once
/// and held. A policy is frozen, so the two cannot come apart.
pub(crate) fn held_policy(
    py: Python<'_>,
    handed: Option<&Bound<'_, PyAny>>,
    inner: &ToolVisibilityPolicy,
) -> PyResult<Py<PyAny>> {
    if let Some(obj) = handed
        && obj.cast::<PyToolVisibilityPolicy>().is_ok()
    {
        return Ok(obj.clone().unbind());
    }
    wrap_policy(py, inner.clone())
}

#[pyfunction]
#[pyo3(signature = (policy, name))]
fn py_policy_admits(policy: Option<Bound<'_, PyAny>>, name: &str) -> PyResult<bool> {
    let parsed = match policy {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => {
            if let Ok(own) = obj.cast::<PyToolVisibilityPolicy>() {
                Some(own.get().inner.clone())
            } else {
                Some(load_value(py_to_value(&obj)?).map_err(|e| ve(obj.py(), e))?)
            }
        }
    };
    Ok(policy_admits(parsed.as_ref(), name))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "tool_registry",
        "protocore._native.contracts.tool_registry",
    )?;
    m.add(
        "TOOL_VISIBILITY_POLICY_METADATA_KEY",
        TOOL_VISIBILITY_POLICY_METADATA_KEY,
    )?;
    m.add_class::<PyToolVisibilityPolicy>()?;
    m.add_function(wrap_pyfunction!(py_policy_admits, &m)?)?;
    m.setattr("policy_admits", m.getattr("py_policy_admits")?)?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyToolVisibilityPolicy, "ToolVisibilityPolicy");
crate::model_class_copy!(
    PyToolVisibilityPolicy,
    "ToolVisibilityPolicy",
    ToolVisibilityPolicy
);
