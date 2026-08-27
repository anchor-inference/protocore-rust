// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PySet, PyType};

use protocore::contracts::tool_registry::{
    policy_admits, ToolVisibilityPolicy, TOOL_VISIBILITY_POLICY_METADATA_KEY,
};

use crate::compat::{
    dump_json, dump_value, frozen_error, json_to_py, kwargs_to_value, load_value, py_to_value,
    pydantic_validation_error, register_submodule,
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

#[pyclass(frozen, name = "ToolVisibilityPolicy", module = "protocore.contracts.tool_registry")]
#[derive(Clone)]
struct PyToolVisibilityPolicy {
    inner: ToolVisibilityPolicy,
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
        let _ = kwargs;
        let _ = py;
        Ok(Self {
            inner: ToolVisibilityPolicy {
                visible: set_from_py(visible)?,
                blocked: set_from_py(blocked)?,
                pinned: set_from_py(pinned)?,
                forced_pinned: set_from_py(forced_pinned)?,
            },
        })
    }
    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ToolVisibilityPolicy"))
    }
    #[getter]
    fn visible(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.visible.iter().cloned())?.unbind().into_any())
    }
    #[getter]
    fn blocked(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.blocked.iter().cloned())?.unbind().into_any())
    }
    #[getter]
    fn pinned(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.pinned.iter().cloned())?.unbind().into_any())
    }
    #[getter]
    fn forced_pinned(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PySet::new(py, self.inner.forced_pinned.iter().cloned())?
            .unbind()
            .into_any())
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
                },
            )?);
        }
        let inner: ToolVisibilityPolicy =
            load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?;
        Ok(Py::new(py, Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ToolVisibilityPolicy =
            crate::compat::load_json(text).map_err(|e| ve(cls.py(), e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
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
    Ok(Py::new(py, PyToolVisibilityPolicy { inner })?.into_any())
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
