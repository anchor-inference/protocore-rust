// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyAttributeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::runtime::rules_activation::{self as rules, HIDDEN_PREFIX, RuleFile};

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

/// One discovered instruction file and where it came from.
#[pyclass(
    frozen,
    subclass,
    name = "RuleFile",
    module = "protocore.runtime.rules_activation"
)]
#[derive(Clone)]
pub(crate) struct PyRuleFile {
    inner: RuleFile,
}

impl PyRuleFile {
    fn wrap(py: Python<'_>, inner: RuleFile) -> PyResult<Py<Self>> {
        Py::new(py, Self { inner })
    }
}

#[pymethods]
impl PyRuleFile {
    #[new]
    #[pyo3(signature = (path, body, origin))]
    fn new(path: String, body: String, origin: String) -> Self {
        Self {
            inner: RuleFile { path, body, origin },
        }
    }

    #[getter]
    fn path(&self) -> String {
        self.inner.path.clone()
    }

    #[getter]
    fn body(&self) -> String {
        self.inner.body.clone()
    }

    #[getter]
    fn origin(&self) -> String {
        self.inner.origin.clone()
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
        self.inner.path.hash(&mut hasher);
        self.inner.body.hash(&mut hasher);
        self.inner.origin.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "RuleFile(path={:?}, body={:?}, origin={:?})",
            self.inner.path, self.inner.body, self.inner.origin
        )
    }
}

fn rule_files_from_py(items: &Bound<'_, PyAny>) -> PyResult<Vec<RuleFile>> {
    let mut out: Vec<RuleFile> = Vec::new();
    for item in items.try_iter()? {
        let item = item?;
        let held = item
            .cast::<PyRuleFile>()
            .map_err(|_| PyValueError::new_err("expected a RuleFile"))?;
        out.push(held.get().inner.clone());
    }
    Ok(out)
}

/// Whether a directory component is skipped by discovery.
#[pyfunction]
#[pyo3(name = "skip_dir")]
fn skip_dir_py(name: &str, rc: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(rules::skip_dir(name, &snapshot_from_py(&rc)?))
}

/// Where this instruction file came from.
#[pyfunction]
#[pyo3(name = "classify_rule_origin")]
#[pyo3(signature = (path, *, project_roots=Vec::new()))]
fn classify_rule_origin_py(path: &str, project_roots: Vec<String>) -> String {
    rules::classify_rule_origin(path, &project_roots)
}

/// Find the instruction files among the paths and bodies the caller offers.
#[pyfunction]
#[pyo3(name = "discover_agents_md")]
#[pyo3(signature = (files, rc, *, project_roots=Vec::new()))]
fn discover_agents_md_py(
    py: Python<'_>,
    files: Bound<'_, PyAny>,
    rc: Bound<'_, PyAny>,
    project_roots: Vec<String>,
) -> PyResult<Py<PyAny>> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for item in files.try_iter()? {
        let item = item?;
        let mut fields: Vec<String> = Vec::new();
        for field in item.try_iter()? {
            fields.push(field?.str()?.extract()?);
        }
        if fields.len() < 2 {
            return Err(PyValueError::new_err(
                "rule file tuple must be (path, body)",
            ));
        }
        pairs.push((fields[0].clone(), fields[1].clone()));
    }
    let found = rules::discover_agents_md(&pairs, &snapshot_from_py(&rc)?, &project_roots);
    let out = PyList::empty(py);
    for rule in found {
        out.append(PyRuleFile::wrap(py, rule)?)?;
    }
    Ok(out.into_any().unbind())
}

/// Every instruction file that could govern this path, outermost first.
#[pyfunction]
#[pyo3(name = "ancestor_rule_paths")]
fn ancestor_rule_paths_py(py: Python<'_>, file_path: &str) -> PyResult<Py<PyAny>> {
    Ok(PyList::new(py, rules::ancestor_rule_paths(file_path))?
        .into_any()
        .unbind())
}

/// Whether this file's instructions may be honoured.
#[pyfunction]
#[pyo3(name = "is_trusted")]
fn is_trusted_py(rule: Bound<'_, PyAny>, rc: Bound<'_, PyAny>) -> PyResult<bool> {
    let held = rule
        .cast::<PyRuleFile>()
        .map_err(|_| PyValueError::new_err("expected a RuleFile"))?;
    Ok(rules::is_trusted(
        &held.get().inner,
        &snapshot_from_py(&rc)?,
    ))
}

/// Activate the instruction files that govern a path the run just touched.
#[pyfunction]
#[pyo3(name = "activate_on_filesystem_touch")]
#[pyo3(signature = (*, touched_path, tool_name, discovered, already_active, rc))]
fn activate_on_filesystem_touch_py(
    py: Python<'_>,
    touched_path: &str,
    tool_name: &str,
    discovered: Bound<'_, PyAny>,
    already_active: Vec<String>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let found = rule_files_from_py(&discovered)?;
    let active = rules::activate_on_filesystem_touch(
        touched_path,
        tool_name,
        &found,
        &already_active,
        &snapshot_from_py(&rc)?,
    );
    Ok(PyList::new(py, active)?.into_any().unbind())
}

/// The bodies of the active instruction files, in activation order.
#[pyfunction]
#[pyo3(name = "bodies_for_prompt")]
fn bodies_for_prompt_py(
    py: Python<'_>,
    discovered: Bound<'_, PyAny>,
    active_paths: Vec<String>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let found = rule_files_from_py(&discovered)?;
    let bodies = rules::bodies_for_prompt(&found, &active_paths, &snapshot_from_py(&rc)?);
    Ok(PyList::new(py, bodies)?.into_any().unbind())
}

/// One rule file as the pair it is written as.
#[pyfunction]
#[pyo3(name = "_as_path_body")]
fn as_path_body_py(item: &Bound<'_, PyAny>) -> PyResult<(String, String)> {
    if item.len()? < 2 {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "rule file tuple must be (path, body)",
        ));
    }
    Ok((
        item.get_item(0)?.str()?.to_string_lossy().into_owned(),
        item.get_item(1)?.str()?.to_string_lossy().into_owned(),
    ))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "rules_activation",
        "protocore._native.runtime.rules_activation",
    )?;
    m.add("HIDDEN_PREFIX", HIDDEN_PREFIX)?;
    m.add_class::<PyRuleFile>()?;
    m.add_function(wrap_pyfunction!(skip_dir_py, &m)?)?;
    m.add_function(wrap_pyfunction!(classify_rule_origin_py, &m)?)?;
    m.add_function(wrap_pyfunction!(discover_agents_md_py, &m)?)?;
    m.add_function(wrap_pyfunction!(ancestor_rule_paths_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_trusted_py, &m)?)?;
    m.add_function(wrap_pyfunction!(activate_on_filesystem_touch_py, &m)?)?;
    m.add_function(wrap_pyfunction!(bodies_for_prompt_py, &m)?)?;
    m.add_function(wrap_pyfunction!(as_path_body_py, &m)?)?;
    Ok(())
}
