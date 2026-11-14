// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.runtime_constants`: the in-process provider of a fixed
//! snapshot and `default_runtime_constants`.
//!
//! The provider keeps its snapshot where the reference's does, in the
//! instance attribute `_snapshot`, so a caller reading or replacing it sees
//! what it would see there; `get` is awaited and answers that attribute.

use pyo3::exceptions::PyStopIteration;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyTuple};

use crate::types::runtime_constants::loop_constants_class;

/// Build a default `LoopConstants` with optional overrides.
#[pyfunction]
#[pyo3(signature = (**overrides))]
fn default_runtime_constants(
    py: Python<'_>,
    overrides: Option<&Bound<'_, PyDict>>,
) -> PyResult<Py<PyAny>> {
    let class = loop_constants_class(py);
    Ok(class.call((), overrides)?.unbind())
}

/// In-memory provider returning a fixed snapshot, for tests and the smoke
/// runtime; a host substitutes its own provider.
#[pyclass(
    subclass,
    dict,
    name = "StaticRuntimeConstantsProvider",
    module = "protocore.runtime.runtime_constants"
)]
struct PyStaticProvider;

#[pymethods]
impl PyStaticProvider {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(args: &Bound<'_, PyTuple>, kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        let _ = (args, kwargs);
        Self
    }

    #[pyo3(signature = (snapshot=None))]
    fn __init__(slf: &Bound<'_, Self>, snapshot: Option<Bound<'_, PyAny>>) -> PyResult<()> {
        let py = slf.py();
        // `snapshot or default_runtime_constants()`, truthiness and all.
        let chosen = match snapshot {
            Some(given) if given.is_truthy()? => given,
            _ => default_runtime_constants(py, None)?.into_bound(py),
        };
        slf.as_any().setattr("_snapshot", chosen)
    }

    /// Return the snapshot (awaitable).
    fn get(slf: &Bound<'_, Self>, tenant_id: &Bound<'_, PyAny>) -> PyResult<Ready> {
        let _ = tenant_id;
        Ok(Ready {
            value: Some(slf.as_any().getattr("_snapshot")?.unbind()),
        })
    }
}

/// An awaitable that is already done: awaiting it gives its value.
#[pyclass(name = "_ReadyValue", module = "protocore.runtime.runtime_constants")]
struct Ready {
    value: Option<Py<PyAny>>,
}

crate::gc::gc_class!(Ready {
    traverse: [value],
    clear: [value]
});

impl Ready {
    fn finish(&mut self) -> PyErr {
        // Taken once: a second step of the same awaitable is an exhausted one.
        match self.value.take() {
            Some(value) => PyStopIteration::new_err((value,)),
            None => PyStopIteration::new_err(()),
        }
    }
}

#[pymethods]
impl Ready {
    fn __await__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self) -> PyResult<Py<PyAny>> {
        Err(self.finish())
    }

    fn send(&mut self, value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let _ = value;
        Err(self.finish())
    }

    #[pyo3(signature = (kind, value=None, traceback=None))]
    fn throw(
        &mut self,
        kind: &Bound<'_, PyAny>,
        value: Option<&Bound<'_, PyAny>>,
        traceback: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = traceback;
        self.value = None;
        let error = match value {
            Some(value) if !value.is_none() => value.clone(),
            _ if kind.is_instance_of::<pyo3::types::PyType>() => kind.call0()?,
            _ => kind.clone(),
        };
        Err(PyErr::from_value(error))
    }

    fn close(&mut self) {
        self.value = None;
    }
}

pub(super) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    let module = crate::surface::namespace::module(rs, "protocore.runtime.runtime_constants")?;
    module.add_function(wrap_pyfunction!(default_runtime_constants, &module)?)?;
    module.add(
        "StaticRuntimeConstantsProvider",
        py.get_type::<PyStaticProvider>(),
    )?;
    Ok(())
}
