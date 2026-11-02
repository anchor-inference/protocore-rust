// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyTuple};

use protocore::runtime::compact_checkpoint::{
    self as ckpt, CompactCheckpoint, DEFAULT_TRACKED_TOOL_NAMES,
};

use crate::compat::{facade_member, json_to_py, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::message_to_py;
use crate::runtime::context::compaction::messages_from_py;

/// One compaction boundary: what was dropped, and what survives it.
#[pyclass(
    frozen,
    subclass,
    name = "CompactCheckpoint",
    module = "protocore.runtime.compact_checkpoint"
)]
pub(crate) struct PyCompactCheckpoint {
    inner: Mutex<CompactCheckpoint>,
}

impl PyCompactCheckpoint {
    pub(crate) fn read(&self) -> CompactCheckpoint {
        self.inner.lock().expect("checkpoint").clone()
    }

    fn wrap(py: Python<'_>, inner: CompactCheckpoint) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

#[pymethods]
impl PyCompactCheckpoint {
    #[new]
    #[pyo3(signature = (entry_id, summary, retained_from_index, file_op_facts=None, instructions=String::new(), reason="manual".to_string()))]
    fn new(
        entry_id: String,
        summary: String,
        retained_from_index: i64,
        file_op_facts: Option<Vec<String>>,
        instructions: String,
        reason: String,
    ) -> Self {
        Self {
            inner: Mutex::new(CompactCheckpoint {
                entry_id,
                summary,
                retained_from_index,
                file_op_facts: file_op_facts.unwrap_or_default(),
                instructions,
                reason,
            }),
        }
    }

    #[getter]
    fn entry_id(&self) -> String {
        self.read().entry_id
    }
    #[setter]
    fn set_entry_id(&self, value: String) {
        self.inner.lock().expect("checkpoint").entry_id = value;
    }
    #[getter]
    fn summary(&self) -> String {
        self.read().summary
    }
    #[setter]
    fn set_summary(&self, value: String) {
        self.inner.lock().expect("checkpoint").summary = value;
    }
    #[getter]
    fn retained_from_index(&self) -> i64 {
        self.read().retained_from_index
    }
    #[setter]
    fn set_retained_from_index(&self, value: i64) {
        self.inner.lock().expect("checkpoint").retained_from_index = value;
    }
    #[getter]
    fn file_op_facts(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyList::new(py, self.read().file_op_facts)?
            .into_any()
            .unbind())
    }
    #[setter]
    fn set_file_op_facts(&self, value: Vec<String>) {
        self.inner.lock().expect("checkpoint").file_op_facts = value;
    }
    #[getter]
    fn instructions(&self) -> String {
        self.read().instructions
    }
    #[setter]
    fn set_instructions(&self, value: String) {
        self.inner.lock().expect("checkpoint").instructions = value;
    }
    #[getter]
    fn reason(&self) -> String {
        self.read().reason
    }
    #[setter]
    fn set_reason(&self, value: String) {
        self.inner.lock().expect("checkpoint").reason = value;
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let checkpoint = self.read();
        let out = PyDict::new(py);
        out.set_item("entry_id", checkpoint.entry_id)?;
        out.set_item("summary", checkpoint.summary)?;
        out.set_item("retained_from_index", checkpoint.retained_from_index)?;
        out.set_item("file_op_facts", PyList::new(py, checkpoint.file_op_facts)?)?;
        out.set_item("instructions", checkpoint.instructions)?;
        out.set_item("reason", checkpoint.reason)?;
        Ok(out.into_any().unbind())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.read() == o.get().read())
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        let checkpoint = self.read();
        format!(
            "CompactCheckpoint(entry_id={:?}, retained_from_index={})",
            checkpoint.entry_id, checkpoint.retained_from_index
        )
    }
}

fn tracked_names(names: Option<Vec<String>>) -> Vec<String> {
    names.unwrap_or_else(|| {
        DEFAULT_TRACKED_TOOL_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect()
    })
}

/// One line per tracked call, so the bare fact outlives the call itself.
#[pyfunction]
#[pyo3(name = "collect_file_op_facts")]
#[pyo3(signature = (history, tracked_tool_names=None))]
fn collect_file_op_facts_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    tracked_tool_names: Option<Vec<String>>,
) -> PyResult<Py<PyAny>> {
    let read = messages_from_py(&history)?;
    let facts = ckpt::collect_file_op_facts(&read, &tracked_names(tracked_tool_names));
    Ok(PyList::new(py, facts)?.into_any().unbind())
}

/// Build the checkpoint for one compaction, or nothing while it is disabled.
#[pyfunction]
#[pyo3(name = "build_checkpoint")]
#[pyo3(signature = (history, *, keep_recent_turns, instructions, reason, enabled, tracked_tool_names=None))]
fn build_checkpoint_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    keep_recent_turns: i64,
    instructions: &str,
    reason: &str,
    enabled: bool,
    tracked_tool_names: Option<Vec<String>>,
) -> PyResult<Py<PyAny>> {
    let read = messages_from_py(&history)?;
    match ckpt::build_checkpoint(
        &read,
        keep_recent_turns,
        instructions,
        reason,
        enabled,
        &tracked_names(tracked_tool_names),
    ) {
        None => Ok(py.None()),
        Some(checkpoint) => Ok(PyCompactCheckpoint::wrap(py, checkpoint)?.into_any()),
    }
}

/// The view the next request is built from: summary, facts, retained tail.
#[pyfunction]
#[pyo3(name = "apply_checkpoint")]
fn apply_checkpoint_py(
    py: Python<'_>,
    history: Bound<'_, PyAny>,
    checkpoint: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let read = messages_from_py(&history)?;
    let held = checkpoint
        .cast::<PyCompactCheckpoint>()
        .ok()
        .map(|c| c.get().read());
    let view = ckpt::apply_checkpoint(&read, held.as_ref());
    let out = PyList::empty(py);
    for message in view {
        out.append(message_to_py(py, message)?)?;
    }
    Ok(out.into_any().unbind())
}

/// Whether the prompt has grown past the room left for a reply.
#[pyfunction]
#[pyo3(name = "overflow_should_compact")]
#[pyo3(signature = (*, used_tokens, window, rc))]
fn overflow_should_compact_py(
    used_tokens: i64,
    window: i64,
    rc: Bound<'_, PyAny>,
) -> PyResult<bool> {
    Ok(ckpt::overflow_should_compact(
        used_tokens,
        window,
        &snapshot_from_py(&rc)?,
    ))
}

/// The roles a file operation can be recorded under.
///
/// Resolved when the caller asks rather than at registration, because the
/// facade that owns the role enumeration is still being built while this
/// module is created.
#[pyfunction]
#[pyo3(name = "file_op_roles")]
fn file_op_roles(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let tool = facade_member(py, "protocore.contracts.types", "MessageRole", "tool")?;
    let assistant = facade_member(py, "protocore.contracts.types", "MessageRole", "assistant")?;
    Ok(PyFrozenSet::new(py, [tool, assistant].iter())?
        .into_any()
        .unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "compact_checkpoint",
        "protocore._native.runtime.compact_checkpoint",
    )?;
    m.add(
        "DEFAULT_TRACKED_TOOL_NAMES",
        PyTuple::new(m.py(), DEFAULT_TRACKED_TOOL_NAMES)?,
    )?;
    m.add_class::<PyCompactCheckpoint>()?;
    m.add_function(wrap_pyfunction!(collect_file_op_facts_py, &m)?)?;
    m.add_function(wrap_pyfunction!(build_checkpoint_py, &m)?)?;
    m.add_function(wrap_pyfunction!(apply_checkpoint_py, &m)?)?;
    m.add_function(wrap_pyfunction!(overflow_should_compact_py, &m)?)?;
    m.add_function(wrap_pyfunction!(file_op_roles, &m)?)?;
    Ok(())
}
