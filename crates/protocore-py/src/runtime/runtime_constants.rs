// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::{snapshot_from_py, wrap_snapshot};
use crate::coroutine::Settled;

/// Build a default constants snapshot, with optional overrides.
#[pyfunction]
#[pyo3(name = "default_runtime_constants", signature = (**overrides))]
fn default_runtime_constants_py(
    py: Python<'_>,
    overrides: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let cls = py
        .import("protocore.contracts.runtime_constants")?
        .getattr("RuntimeConstants")?;
    Ok(cls.call((), overrides)?.unbind())
}

/// An in-memory provider that answers every scope with one fixed snapshot.
#[pyclass(
    frozen,
    subclass,
    name = "StaticRuntimeConstantsProvider",
    module = "protocore.runtime.runtime_constants"
)]
pub(crate) struct PyStaticRuntimeConstantsProvider {
    snapshot: protocore::contracts::runtime_constants::RuntimeConstants,
}

#[pymethods]
impl PyStaticRuntimeConstantsProvider {
    #[new]
    #[pyo3(signature = (snapshot=None))]
    fn new(py: Python<'_>, snapshot: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        let snapshot = match snapshot {
            Some(obj) if !obj.is_none() => snapshot_from_py(&obj)?,
            _ => snapshot_from_py(&default_runtime_constants_py(py, None)?.bind(py).clone())?,
        };
        Ok(Self { snapshot })
    }

    fn get(&self, py: Python<'_>, tenant_id: &str) -> PyResult<Py<Settled>> {
        let _ = tenant_id;
        Settled::value(py, wrap_snapshot(py, self.snapshot.clone())?)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "runtime_constants",
        "protocore._native.runtime.runtime_constants",
    )?;
    m.add_class::<PyStaticRuntimeConstantsProvider>()?;
    m.add_function(wrap_pyfunction!(default_runtime_constants_py, &m)?)?;
    Ok(())
}
