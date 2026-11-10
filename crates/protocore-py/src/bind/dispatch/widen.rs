// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.permission_widen`: session command grants.
//!
//! The matching and widening are the crate's
//! (`protocore::runtime::permission_widen`). A grant is read by its two
//! attributes, as the reference reads it, so a host's own object with
//! `kind` and `value` is matched too; a `value` that is no `str` is split
//! with its own `split()`, as `grant.value.split()` would.

use protocore::runtime::permission_widen::{
    self as core, CommandGrant, GRANT_EXACT, GRANT_MULTIPLEXER_VERB, GRANT_PROGRAM,
};
use protocore::runtime::text_analysis::pystr;
use pyo3::exceptions::{PyIndexError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyType};

use crate::bind::leaves::add_function;
use crate::native_dataclass;

pub(crate) const MODULE: &str = "protocore.runtime.permission_widen";

const METACHAR_PATTERN: &str = r"[|&;<>`$(){}]|&&|\|\|";
const ENV_ASSIGN_PATTERN: &str = r"^[A-Za-z_][A-Za-z0-9_]*= ";

native_dataclass!(
    PyCommandGrant,
    "CommandGrant",
    "protocore.runtime.permission_widen"
);

impl PyCommandGrant {
    pub(crate) fn make(py: Python<'_>, grant: &CommandGrant) -> PyResult<Py<PyCommandGrant>> {
        Py::new(
            py,
            Self::of(vec![
                PyString::new(py, &grant.kind).into_any().unbind(),
                PyString::new(py, &grant.value).into_any().unbind(),
            ]),
        )
    }
}

#[pymethods]
impl PyCommandGrant {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("kind", self.field(py, "kind"))?;
        out.set_item("value", self.field(py, "value"))?;
        Ok(out)
    }

    /// Read back a grant `to_dict` wrote; an unknown kind is `exact`.
    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, PyType>,
        raw: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kind = raw.call_method1("get", ("kind", GRANT_EXACT))?.str()?;
        let narrowed = CommandGrant::from_parts(Some(kind.to_str()?), None).kind;
        let value = raw.call_method1("get", ("value", ""))?.str()?;
        cls.call1((narrowed, value))
    }
}

/// The command as the crate reads it.
fn text(command: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(command.cast::<PyString>()?.to_str()?.to_owned())
}

#[pyfunction]
fn has_metachar_or_env(command: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::has_metachar_or_env(&text(command)?))
}

fn multiplexers(rc: &Bound<'_, PyAny>) -> PyResult<String> {
    rc.getattr("permission_widening_multiplexer_verbs")?
        .extract()
}

/// What a widen button would store. Metachar / VAR= stay exact.
#[pyfunction]
fn preview_widen(
    py: Python<'_>,
    command: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<Py<PyCommandGrant>> {
    let command = text(command)?;
    // `rc` is read only when the command is a plain one, as the reference
    // reads it after the early return.
    let parts = pystr::split_whitespace(pystr::strip(&command)).count();
    let verbs = if parts == 0 || core::has_metachar_or_env(&command) {
        String::new()
    } else {
        multiplexers(rc)?
    };
    PyCommandGrant::make(py, &core::preview_widen_with(&command, &verbs))
}

/// `grant.value.split()` of any value.
fn split_value(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    if let Ok(text) = value.cast::<PyString>() {
        return Ok(pystr::split_whitespace(text.to_str()?)
            .map(str::to_owned)
            .collect());
    }
    value.call_method0("split")?.extract()
}

/// `grant_covers(grant, command)` over a grant read by its attributes.
pub(crate) fn covers(grant: &Bound<'_, PyAny>, command: &str) -> PyResult<bool> {
    let kind = grant.getattr("kind")?;
    let kind = kind.cast::<PyString>().ok().map(|k| k.to_string());
    let value = grant.getattr("value")?;
    let stripped = pystr::strip(command);
    match kind.as_deref() {
        Some(GRANT_EXACT) => return value.eq(stripped),
        Some(GRANT_PROGRAM | GRANT_MULTIPLEXER_VERB) => {}
        _ => return Ok(false),
    }
    if core::has_metachar_or_env(stripped) {
        return Ok(false);
    }
    let parts: Vec<&str> = pystr::split_whitespace(stripped).collect();
    if parts.is_empty() {
        return Ok(false);
    }
    if kind.as_deref() == Some(GRANT_PROGRAM) {
        return value.eq(parts[0]);
    }
    let want = split_value(&value)?;
    let grant = CommandGrant::new(GRANT_MULTIPLEXER_VERB, want.join(" "));
    core::grant_covers(&grant, stripped).map_err(|e| PyIndexError::new_err(e.to_string()))
}

/// Session grant match. Operator allowlist prefix semantics are NOT reused.
#[pyfunction]
fn grant_covers(grant: &Bound<'_, PyAny>, command: &Bound<'_, PyAny>) -> PyResult<bool> {
    covers(grant, &text(command)?)
}

#[pyfunction]
#[pyo3(signature = (grants, command, *, kind, rc))]
fn apply_widen<'py>(
    py: Python<'py>,
    grants: &Bound<'py, PyAny>,
    command: &Bound<'py, PyAny>,
    kind: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    if !rc.getattr("permission_widening_enabled")?.is_truthy()? {
        return Err(PyValueError::new_err(core::WIDENING_DISABLED));
    }
    let command = text(command)?;
    let kind = kind
        .cast::<PyString>()
        .map(|k| k.to_string())
        .unwrap_or_default();
    let parts = pystr::split_whitespace(pystr::strip(&command)).count();
    // `preview_widen(command, rc)` runs whatever the kind (`:100`).
    let verbs = if parts == 0 || core::has_metachar_or_env(&command) {
        String::new()
    } else {
        multiplexers(rc)?
    };
    let stored = core::widened(&command, &kind, &verbs);
    let out = PyList::empty(py);
    for grant in grants.try_iter()? {
        out.append(grant?)?;
    }
    out.append(PyCommandGrant::make(py, &stored)?)?;
    Ok(out)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyCommandGrant>()?;
    let re = py.import("re")?;
    ns.add(
        "_METACHAR",
        re.call_method1("compile", (METACHAR_PATTERN,))?,
    )?;
    ns.add(
        "_ENV_ASSIGN",
        re.call_method1("compile", (ENV_ASSIGN_PATTERN,))?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(has_metachar_or_env, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(preview_widen, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(grant_covers, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(apply_widen, &ns)?)?;
    Ok(())
}
