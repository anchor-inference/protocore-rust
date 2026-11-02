// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_Unbuilt`: the stand-in the facade binds for a name whose native
//! translation has not landed yet.
//!
//! A stand-in can be imported, printed, compared by identity, put into a
//! type union and used as a base class, so every facade module imports and
//! every test module that names it is collected. Anything that would use the
//! name — calling it, reading an attribute, `isinstance` against it,
//! iterating it, asking for its truth value, constructing a subclass of it —
//! raises `protocore._rs.UnbuiltError` naming it. The error subclasses
//! `NotImplementedError`, so a gate can tell "not built yet" from "built and
//! wrong" by the exception type alone.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use pyo3::exceptions::{PyAttributeError, PyNotImplementedError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple, PyType};

pyo3::create_exception!(
    protocore._rs,
    UnbuiltError,
    PyNotImplementedError,
    "A name of the package whose native translation is not in this build."
);

/// Every stand-in the facade made, in the order it made them.
static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// How many times any stand-in refused to be used.
static HITS: AtomicU64 = AtomicU64::new(0);

/// The text of the error a stand-in raises.
fn message(qualname: &str) -> String {
    format!("{qualname} is not built yet: its native translation has not landed in this wheel")
}

fn unbuilt(qualname: &str) -> PyErr {
    HITS.fetch_add(1, Ordering::Relaxed);
    UnbuiltError::new_err(message(qualname))
}

/// `(module, name)` of a dotted qualified name.
fn split(qualname: &str) -> (&str, &str) {
    match qualname.rsplit_once('.') {
        Some((module, name)) => (module, name),
        None => ("", qualname),
    }
}

fn is_dunder(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

#[pyclass(frozen, name = "_Unbuilt", module = "protocore._rs")]
pub struct Unbuilt {
    qualname: String,
    base: OnceLock<Py<PyType>>,
}

#[pymethods]
impl Unbuilt {
    #[new]
    fn new(qualname: String) -> Self {
        NAMES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(qualname.clone());
        Self {
            qualname,
            base: OnceLock::new(),
        }
    }

    #[getter(__name__)]
    fn name(&self) -> &str {
        split(&self.qualname).1
    }

    #[getter(__qualname__)]
    fn qualified(&self) -> &str {
        split(&self.qualname).1
    }

    #[getter(__module__)]
    fn module(&self) -> &str {
        split(&self.qualname).0
    }

    /// The full dotted name this stands in for.
    #[getter(__unbuilt__)]
    fn unbuilt_name(&self) -> &str {
        &self.qualname
    }

    fn __repr__(&self) -> String {
        format!("<unbuilt {}>", self.qualname)
    }

    #[pyo3(signature = (*_args, **_kwargs))]
    fn __call__(
        &self,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    /// Only reached for names normal lookup does not find. A dunder is
    /// answered as absent, which is what `import`, `typing` and `inspect`
    /// probe for; any other name is a use of the stand-in.
    fn __getattr__(&self, name: &str) -> PyResult<Py<PyAny>> {
        if is_dunder(name) {
            return Err(PyAttributeError::new_err(name.to_owned()));
        }
        Err(unbuilt(&self.qualname))
    }

    fn __instancecheck__(&self, _instance: &Bound<'_, PyAny>) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    fn __subclasscheck__(&self, _subclass: &Bound<'_, PyAny>) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    fn __iter__(&self) -> PyResult<Py<PyAny>> {
        Err(unbuilt(&self.qualname))
    }

    fn __bool__(&self) -> PyResult<bool> {
        Err(unbuilt(&self.qualname))
    }

    /// `Name[...]` in an annotation or a base list stays the stand-in.
    fn __getitem__(slf: Py<Self>, _item: &Bound<'_, PyAny>) -> Py<Self> {
        slf
    }

    fn __or__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        union(slf.as_any(), other)
    }

    fn __ror__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        union(other, slf.as_any())
    }

    /// Used as a base class, the stand-in gives a plain class whose
    /// construction raises: a module that subclasses an unbuilt class at
    /// import time imports, and only building an instance fails.
    fn __mro_entries__<'py>(
        slf: &Bound<'py, Self>,
        _bases: &Bound<'py, PyTuple>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let this = slf.get();
        let base = match this.base.get() {
            Some(base) => base.clone_ref(py),
            None => {
                let (module, name) = split(&this.qualname);
                let namespace = PyDict::new(py);
                namespace.set_item("__module__", module)?;
                namespace.set_item("__qualname__", name)?;
                namespace.set_item("__unbuilt__", &this.qualname)?;
                // The stand-in itself is the constructor: calling it raises.
                namespace.set_item("__new__", slf)?;
                let made = py
                    .get_type::<PyType>()
                    .call1((name, PyTuple::empty(py), namespace))?
                    .cast_into::<PyType>()?
                    .unbind();
                let _ = this.base.set(made.clone_ref(py));
                this.base.get().map_or(made, |b| b.clone_ref(py))
            }
        };
        PyTuple::new(py, [base])
    }
}

fn union(left: &Bound<'_, PyAny>, right: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = left.py();
    let members = PyTuple::new(py, [left, right])?;
    Ok(py
        .import("typing")?
        .getattr("Union")?
        .get_item(members)?
        .unbind())
}

/// Every name the facade bound to a stand-in, in the order it did so.
#[pyfunction]
fn unbuilt_names() -> Vec<String> {
    NAMES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// How many times a stand-in refused to be used in this process.
#[pyfunction]
fn unbuilt_hits() -> u64 {
    HITS.load(Ordering::Relaxed)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Unbuilt>()?;
    m.add("UnbuiltError", m.py().get_type::<UnbuiltError>())?;
    m.add_function(wrap_pyfunction!(unbuilt_names, m)?)?;
    m.add_function(wrap_pyfunction!(unbuilt_hits, m)?)?;
    Ok(())
}
