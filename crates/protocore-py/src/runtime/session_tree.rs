// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};
use uuid::Uuid;

use protocore::runtime::session_tree::{
    self as tree, KIND_CLONE, KIND_FORK, REASON_CLONE_REQUIRES_SETTLED, REASON_TREE_DISABLED,
};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;

/// A session that starts life holding a copy of another one's transcript.
///
/// The transcript and the record are the caller's own objects, not a
/// serialised picture of them: a branch's history holds the very messages the
/// source held, and a caller amends the record in place the way the reference
/// does when a fork becomes a clone.
#[pyclass(
    subclass,
    name = "SessionBranch",
    module = "protocore.runtime.session_tree"
)]
pub(crate) struct PySessionBranch {
    #[pyo3(get, set)]
    session_id: Py<PyAny>,
    #[pyo3(get, set)]
    parent_session_id: Py<PyAny>,
    #[pyo3(get, set)]
    history: Py<PyAny>,
    #[pyo3(get, set)]
    audit: Py<PyAny>,
}

#[pymethods]
impl PySessionBranch {
    #[new]
    #[pyo3(signature = (session_id, parent_session_id, history, audit))]
    fn new(
        session_id: Py<PyAny>,
        parent_session_id: Py<PyAny>,
        history: Py<PyAny>,
        audit: Py<PyAny>,
    ) -> Self {
        Self {
            session_id,
            parent_session_id,
            history,
            audit,
        }
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "SessionBranch(session_id={}, parent_session_id={}, history={}, audit={})",
            self.session_id.bind(py).repr()?,
            self.parent_session_id.bind(py).repr()?,
            self.history.bind(py).repr()?,
            self.audit.bind(py).repr()?,
        ))
    }
}

fn record(py: Python<'_>, parent_session_id: &str, actor: &str, kind: &str) -> PyResult<Py<PyAny>> {
    let out = PyDict::new(py);
    for (key, value) in tree::audit(parent_session_id, actor, kind) {
        out.set_item(key, value)?;
    }
    Ok(out.into_any().unbind())
}

/// Refuse to branch a session when the scope has branching turned off.
#[pyfunction]
#[pyo3(name = "refuse_tree_when_disabled")]
fn refuse_tree_when_disabled_py(enabled: bool) -> PyResult<()> {
    if !enabled {
        return Err(PyValueError::new_err(REASON_TREE_DISABLED));
    }
    Ok(())
}

/// Branch from one message of a transcript, without touching the source.
#[pyfunction]
#[pyo3(
    name = "fork_session",
    signature = (history, *, upto_index, parent_session_id, rc, actor = "user".to_string())
)]
fn fork_session_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    upto_index: i64,
    parent_session_id: String,
    rc: Bound<'_, PyAny>,
    actor: String,
) -> PyResult<Py<PySessionBranch>> {
    let snapshot = snapshot_from_py(&rc)?;
    refuse_tree_when_disabled_py(snapshot.session_tree_enabled)?;
    let held: Vec<Py<PyAny>> = history
        .try_iter()?
        .map(|item| item.map(Bound::unbind))
        .collect::<PyResult<_>>()?;
    let keep = tree::copied_count(
        held.len(),
        upto_index,
        snapshot.session_tree_max_copy_messages,
    );
    let copied = PyList::empty(py);
    for message in held.into_iter().take(keep) {
        copied.append(message)?;
    }
    Py::new(
        py,
        PySessionBranch {
            session_id: Uuid::new_v4()
                .to_string()
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            parent_session_id: parent_session_id
                .clone()
                .into_pyobject(py)?
                .into_any()
                .unbind(),
            history: copied.into_any().unbind(),
            audit: record(py, &parent_session_id, &actor, KIND_FORK)?,
        },
    )
}

/// Branch from a whole settled transcript, without touching the source.
#[pyfunction]
#[pyo3(
    name = "clone_session",
    signature = (history, *, settled, parent_session_id, rc, actor = "user".to_string())
)]
fn clone_session_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    settled: bool,
    parent_session_id: String,
    rc: Bound<'_, PyAny>,
    actor: String,
) -> PyResult<Py<PySessionBranch>> {
    let snapshot = snapshot_from_py(&rc)?;
    refuse_tree_when_disabled_py(snapshot.session_tree_enabled)?;
    if !settled {
        return Err(PyValueError::new_err(REASON_CLONE_REQUIRES_SETTLED));
    }
    let length = history.len()? as i64;
    let branch = fork_session_py(py, history, length - 1, parent_session_id, rc, actor)?;
    // The record is amended in place rather than rebuilt, so a caller holding
    // the mapping sees the branch become a clone.
    branch
        .borrow(py)
        .audit
        .bind(py)
        .set_item("kind", KIND_CLONE)?;
    Ok(branch)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "session_tree",
        "protocore._native.runtime.session_tree",
    )?;
    m.add_class::<PySessionBranch>()?;
    m.add_function(wrap_pyfunction!(refuse_tree_when_disabled_py, &m)?)?;
    m.add_function(wrap_pyfunction!(fork_session_py, &m)?)?;
    m.add_function(wrap_pyfunction!(clone_session_py, &m)?)?;
    Ok(())
}
