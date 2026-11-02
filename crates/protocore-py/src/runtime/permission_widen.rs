// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyAttributeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};

use protocore::runtime::permission_widen::{self as widen, CommandGrant, GrantKind};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;

fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

/// One stored approval: the shape it records, and the text that shape is about.
#[pyclass(
    frozen,
    subclass,
    name = "CommandGrant",
    module = "protocore.runtime.permission_widen"
)]
#[derive(Clone)]
pub(crate) struct PyCommandGrant {
    inner: CommandGrant,
}

impl PyCommandGrant {
    fn wrap(py: Python<'_>, inner: CommandGrant) -> PyResult<Py<Self>> {
        Py::new(py, Self { inner })
    }
}

#[pymethods]
impl PyCommandGrant {
    #[new]
    #[pyo3(signature = (kind, value))]
    fn new(kind: String, value: String) -> Self {
        // The reference is a plain dataclass: it stores whatever text it was
        // handed and only the readers ever judge it, so an unknown kind is
        // kept as written rather than refused here.
        Self {
            inner: CommandGrant {
                kind: GrantKind::parse(&kind).unwrap_or(GrantKind::Exact),
                value,
            },
        }
    }

    #[getter]
    fn kind(&self) -> &'static str {
        self.inner.kind.as_str()
    }

    #[getter]
    fn value(&self) -> String {
        self.inner.value.clone()
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let out = PyDict::new(py);
        out.set_item("kind", self.inner.kind.as_str())?;
        out.set_item("value", &self.inner.value)?;
        Ok(out.unbind())
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "CommandGrant(kind={:?}, value={:?})",
            self.inner.kind.as_str(),
            self.inner.value
        )
    }
}

/// Read a grant out of whatever a caller kept in the session bag.
///
/// The reference annotates `CommandGrant` and then reads `.kind` and `.value`,
/// so anything carrying those two attributes is a grant as far as the match is
/// concerned — a host stores its own record and this still answers.
fn grant_parts(grant: &Bound<'_, PyAny>) -> PyResult<(String, String)> {
    let kind: String = grant.getattr("kind")?.extract()?;
    let value: String = grant.getattr("value")?.extract()?;
    Ok((kind, value))
}

/// True when the command carries shell punctuation or opens with `VAR=`.
#[pyfunction]
#[pyo3(name = "has_metachar_or_env")]
fn has_metachar_or_env_py(command: &str) -> bool {
    widen::has_metachar_or_env(command)
}

/// What a widen button would store. Metachar / `VAR=` stay exact.
#[pyfunction]
#[pyo3(name = "preview_widen", signature = (command, rc))]
fn preview_widen_py(
    py: Python<'_>,
    command: &str,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyCommandGrant>> {
    let snapshot = snapshot_from_py(&rc)?;
    PyCommandGrant::wrap(
        py,
        widen::preview_widen(command, &snapshot.permission_widening_multiplexer_verbs),
    )
}

/// Session grant match. Operator allowlist prefix semantics are NOT reused.
#[pyfunction]
#[pyo3(name = "grant_covers", signature = (grant, command))]
fn grant_covers_py(grant: Bound<'_, PyAny>, command: &str) -> PyResult<bool> {
    let (kind, value) = grant_parts(&grant)?;
    let Some(kind) = GrantKind::parse(&kind) else {
        return Ok(false);
    };
    Ok(widen::grant_covers(&kind, &value, command))
}

/// Add the grant a widen produces to the ones the session already holds.
///
/// The grants already stored are handed back as they are — a host that keeps
/// its own record gets its own record back, not a copy of it.
#[pyfunction]
#[pyo3(name = "apply_widen", signature = (grants, command, *, kind, rc))]
fn apply_widen_py(
    py: Python<'_>,
    grants: Bound<'_, PyAny>,
    command: &str,
    kind: &str,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyList>> {
    let snapshot = snapshot_from_py(&rc)?;
    if !snapshot.permission_widening_enabled {
        return Err(PyValueError::new_err("permission_widening_disabled"));
    }
    let Some(wanted) = GrantKind::parse(kind) else {
        return Err(PyValueError::new_err(format!(
            "unknown grant kind: '{kind}'"
        )));
    };
    let out = PyList::empty(py);
    for existing in grants.try_iter()? {
        out.append(existing?)?;
    }
    let stored = widen::widened_grant(
        command,
        &wanted,
        &snapshot.permission_widening_multiplexer_verbs,
    );
    out.append(PyCommandGrant::wrap(py, stored)?)?;
    Ok(out.unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "permission_widen",
        "protocore._native.runtime.permission_widen",
    )?;
    m.add_class::<PyCommandGrant>()?;
    m.add_function(wrap_pyfunction!(has_metachar_or_env_py, &m)?)?;
    m.add_function(wrap_pyfunction!(preview_widen_py, &m)?)?;
    m.add_function(wrap_pyfunction!(grant_covers_py, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_widen_py, &m)?)?;
    Ok(())
}
