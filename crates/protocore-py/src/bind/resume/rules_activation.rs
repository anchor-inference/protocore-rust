// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.rules_activation`: `RuleFile` (a frozen slotted
//! dataclass), `HIDDEN_PREFIX` and the seven functions. Every decision is
//! the crate's; a rule the caller hands in is read by its attributes
//! (`path`, `body`, `origin`), as the reference's code reads it, and a
//! `RuleFile` the binding builds holds the strings the crate decided.

use protocore::contracts::tool_roles::{ToolRole, ToolRoleMap};
use protocore::runtime::rules_activation as rules;
use protocore::runtime::rules_activation::{HIDDEN_PREFIX, RuleFile};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyTuple};

use super::dataclass::{FieldDefault, shape};
use crate::bind::leaves::{add_function, facade_attr, slotted_frozen_error};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.rules_activation";
const FIELDS: &[&str] = &["path", "body", "origin"];

/// `RuleFile(path, body, origin)`: one discovered rule file.
#[pyclass(
    name = "RuleFile",
    module = "protocore.runtime.rules_activation",
    frozen
)]
pub(crate) struct PyRuleFile {
    path: Py<PyAny>,
    body: Py<PyAny>,
    origin: Py<PyAny>,
}

crate::gc::gc_class!(PyRuleFile {
    traverse: [path, body, origin]
});

impl PyRuleFile {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [self.path.bind(py), self.body.bind(py), self.origin.bind(py)],
        )
    }

    fn of(py: Python<'_>, rule: RuleFile) -> PyResult<Self> {
        Ok(Self {
            path: rule.path.into_pyobject(py)?.into_any().unbind(),
            body: rule.body.into_pyobject(py)?.into_any().unbind(),
            origin: rule.origin.into_pyobject(py)?.into_any().unbind(),
        })
    }
}

#[pymethods]
impl PyRuleFile {
    #[new]
    fn new(path: Py<PyAny>, body: Py<PyAny>, origin: Py<PyAny>) -> Self {
        Self { path, body, origin }
    }

    #[getter]
    fn path(&self, py: Python<'_>) -> Py<PyAny> {
        self.path.clone_ref(py)
    }

    #[getter]
    fn body(&self, py: Python<'_>) -> Py<PyAny> {
        self.body.clone_ref(py)
    }

    #[getter]
    fn origin(&self, py: Python<'_>) -> Py<PyAny> {
        self.origin.clone_ref(py)
    }

    /// `{"path": ..., "body": ..., "origin": ...}`.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("path", self.path.bind(py))?;
        out.set_item("body", self.body.bind(py))?;
        out.set_item("origin", self.origin.bind(py))?;
        Ok(out)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(py, "RuleFile", name, FIELDS, false))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(py, "RuleFile", name, FIELDS, true))
    }

    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let equal = slf.get().fields(py)?.eq(other.get().fields(py)?)?;
        Ok(PyBool::new(py, equal).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "RuleFile(path={}, body={}, origin={})",
            self.path.bind(py).repr()?,
            self.body.bind(py).repr()?,
            self.origin.bind(py).repr()?
        ))
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        Ok((slf.get_type().into_any(), slf.get().fields(slf.py())?))
    }
}

/// A rule as the reference reads it: by its attributes.
fn rule_of(item: &Bound<'_, PyAny>) -> PyResult<RuleFile> {
    Ok(RuleFile {
        path: item.getattr("path")?.extract()?,
        body: item.getattr("body")?.extract()?,
        origin: item.getattr("origin")?.extract()?,
    })
}

fn rules_of(items: &Bound<'_, PyAny>) -> PyResult<Vec<RuleFile>> {
    items.try_iter()?.map(|item| rule_of(&item?)).collect()
}

/// `str(x)` of every item of `project_roots`.
fn roots_of(roots: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<String>> {
    match roots {
        None => Ok(Vec::new()),
        Some(roots) => roots.try_iter()?.map(|raw| raw?.str()?.extract()).collect(),
    }
}

#[pyfunction]
fn skip_dir(name: &str, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(rules::skip_dir(name, snapshot_of(rc)?.as_ref()))
}

#[pyfunction]
#[pyo3(signature = (path, *, project_roots = None))]
fn classify_rule_origin(path: &str, project_roots: Option<&Bound<'_, PyAny>>) -> PyResult<String> {
    Ok(rules::classify_rule_origin(path, &roots_of(project_roots)?).to_string())
}

/// `_as_path_body(item)`: `(str(item[0]), str(item[1]))`, refusing a tuple
/// shorter than two.
#[pyfunction]
fn _as_path_body(item: &Bound<'_, PyAny>) -> PyResult<(String, String)> {
    if item.len()? < 2 {
        return Err(PyValueError::new_err(
            "rule file tuple must be (path, body)",
        ));
    }
    Ok((
        item.get_item(0)?.str()?.extract()?,
        item.get_item(1)?.str()?.extract()?,
    ))
}

#[pyfunction]
#[pyo3(signature = (files, rc, *, project_roots = None))]
fn discover_agents_md<'py>(
    py: Python<'py>,
    files: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    project_roots: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let rc = snapshot_of(rc)?;
    if !rc.rules_discovery_enabled {
        return Ok(PyList::empty(py));
    }
    let mut pairs = Vec::new();
    for item in files.try_iter()? {
        // `tuple(item)` first, as the reference does.
        let item = PyTuple::new(py, item?.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
        pairs.push(_as_path_body(item.as_any())?);
    }
    let found = rules::discover_agents_md(&pairs, &rc, &roots_of(project_roots)?);
    PyList::new(
        py,
        found
            .into_iter()
            .map(|rule| Py::new(py, PyRuleFile::of(py, rule)?))
            .collect::<PyResult<Vec<_>>>()?,
    )
}

#[pyfunction]
fn ancestor_rule_paths(file_path: &str) -> Vec<String> {
    rules::ancestor_rule_paths(file_path)
}

#[pyfunction]
fn is_trusted(rule: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(rules::is_trusted(
        &rule_of(rule)?,
        snapshot_of(rc)?.as_ref(),
    ))
}

/// Whether the role map gives `tool_name` the shell role: the native map's
/// own answer, or a host map's `has_role`.
fn runs_shell(roles: Option<&Bound<'_, PyAny>>, tool_name: &str) -> PyResult<bool> {
    let Some(roles) = roles else {
        return Ok(ToolRoleMap::default().has_role(Some(tool_name), ToolRole::RunsShell));
    };
    if let Ok(native) = roles.cast::<PyToolRoleMap>() {
        return Ok(native
            .get()
            .inner
            .has_role(Some(tool_name), ToolRole::RunsShell));
    }
    let role = facade_attr(roles.py(), "protocore.contracts.tool_roles", "ToolRole")?
        .getattr("runs_shell")?;
    roles
        .call_method1("has_role", (tool_name, role))?
        .is_truthy()
}

#[pyfunction]
#[pyo3(signature = (*, touched_path, tool_name, discovered, already_active, rc, roles = None))]
fn activate_on_filesystem_touch(
    touched_path: &str,
    tool_name: &str,
    discovered: &Bound<'_, PyAny>,
    already_active: Vec<String>,
    rc: &Bound<'_, PyAny>,
    roles: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<String>> {
    let rc = snapshot_of(rc)?;
    // The shell question is only asked once discovery is on, as on the pin.
    let shell = rc.rules_discovery_enabled && runs_shell(roles, tool_name)?;
    Ok(rules::activate_on_filesystem_touch_with(
        touched_path,
        shell,
        &rules_of(discovered)?,
        &already_active,
        &rc,
    ))
}

#[pyfunction]
fn bodies_for_prompt(
    discovered: &Bound<'_, PyAny>,
    active_paths: Vec<String>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<Vec<String>> {
    Ok(rules::bodies_for_prompt(
        &rules_of(discovered)?,
        &active_paths,
        snapshot_of(rc)?.as_ref(),
    ))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("HIDDEN_PREFIX", HIDDEN_PREFIX)?;
    let class = py.get_type::<PyRuleFile>();
    shape(
        py,
        &class,
        &[
            ("path", "str", FieldDefault::Required),
            ("body", "str", FieldDefault::Required),
            ("origin", "str", FieldDefault::Required),
        ],
        true,
    )?;
    ns.add("RuleFile", class)?;
    for function in [
        wrap_pyfunction!(skip_dir, &ns)?,
        wrap_pyfunction!(classify_rule_origin, &ns)?,
        wrap_pyfunction!(_as_path_body, &ns)?,
        wrap_pyfunction!(discover_agents_md, &ns)?,
        wrap_pyfunction!(ancestor_rule_paths, &ns)?,
        wrap_pyfunction!(is_trusted, &ns)?,
        wrap_pyfunction!(activate_on_filesystem_touch, &ns)?,
        wrap_pyfunction!(bodies_for_prompt, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
