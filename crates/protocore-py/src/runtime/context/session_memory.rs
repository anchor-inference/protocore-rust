// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};
use serde_json::Value;

use protocore::runtime::context::session_memory::{
    self, ArtifactLedger, END_OF_SUMMARY_MARKER, FoldResult, SUMMARY_SYSTEM, SessionMemory,
};

use crate::compat::{json_to_py, py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::contracts::types::{message_from_py, message_to_py};
use crate::runtime::context::compaction::messages_from_py;

/// Read a path-to-snapshot mapping, keeping the order the caller wrote it in.
fn content_map(mapping: Option<Bound<'_, PyDict>>) -> PyResult<IndexMap<String, String>> {
    let mut out = IndexMap::new();
    if let Some(mapping) = mapping {
        for (key, value) in mapping.iter() {
            out.insert(key.extract::<String>()?, value.extract::<String>()?);
        }
    }
    Ok(out)
}

fn ledger_value(obj: &Bound<'_, PyAny>) -> PyResult<ArtifactLedger> {
    if let Ok(own) = obj.cast::<PyArtifactLedger>() {
        return Ok(own.borrow().inner.clone());
    }
    Ok(ArtifactLedger::from_value(Some(&py_to_value(obj)?)))
}

fn memory_value(obj: &Bound<'_, PyAny>) -> PyResult<SessionMemory> {
    if let Ok(own) = obj.cast::<PySessionMemory>() {
        return Ok(own.borrow().inner.clone());
    }
    Ok(SessionMemory::from_value(Some(&py_to_value(obj)?)))
}

/// Structured file registry built only from parsed tool-call arguments.
#[pyclass(
    subclass,
    name = "ArtifactLedger",
    module = "protocore.runtime.context.session_memory"
)]
#[derive(Clone)]
pub(crate) struct PyArtifactLedger {
    inner: ArtifactLedger,
}

#[pymethods]
impl PyArtifactLedger {
    #[new]
    #[pyo3(signature = (files=None, content=None))]
    fn new(
        files: Option<Vec<String>>,
        content: Option<Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: ArtifactLedger {
                files: files.unwrap_or_default(),
                content: content_map(content)?,
            },
        })
    }

    #[getter]
    fn files(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyList::new(py, &self.inner.files)?.into_any().unbind())
    }

    #[setter]
    fn set_files(&mut self, files: Vec<String>) {
        self.inner.files = files;
    }

    #[getter]
    fn content(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mapping = PyDict::new(py);
        for (path, snapshot) in &self.inner.content {
            mapping.set_item(path, snapshot)?;
        }
        Ok(mapping.into_any().unbind())
    }

    #[setter]
    fn set_content(&mut self, content: Option<Bound<'_, PyDict>>) -> PyResult<()> {
        self.inner.content = content_map(content)?;
        Ok(())
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.to_value())
    }

    #[classmethod]
    #[pyo3(signature = (data))]
    fn from_dict(cls: &Bound<'_, PyType>, data: Option<Bound<'_, PyAny>>) -> PyResult<Py<Self>> {
        let inner = match data {
            None => ArtifactLedger::default(),
            Some(obj) if obj.is_none() => ArtifactLedger::default(),
            Some(obj) => ArtifactLedger::from_value(Some(&py_to_value(&obj)?)),
        };
        Py::new(cls.py(), Self { inner })
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!("ArtifactLedger(files={:?})", self.inner.files)
    }
}

/// The durable, per-session structured memory carried across runs.
#[pyclass(
    subclass,
    name = "SessionMemory",
    module = "protocore.runtime.context.session_memory"
)]
#[derive(Clone)]
pub(crate) struct PySessionMemory {
    inner: SessionMemory,
}

#[pymethods]
impl PySessionMemory {
    #[new]
    #[pyo3(signature = (running_summary=None, ledger=None, turn_index=0, cumulative_raw_tokens=0, stale_fold_count=0))]
    fn new(
        running_summary: Option<String>,
        ledger: Option<Bound<'_, PyAny>>,
        turn_index: i64,
        cumulative_raw_tokens: i64,
        stale_fold_count: i64,
    ) -> PyResult<Self> {
        let ledger = match ledger {
            None => ArtifactLedger::default(),
            Some(obj) if obj.is_none() => ArtifactLedger::default(),
            Some(obj) => ledger_value(&obj)?,
        };
        Ok(Self {
            inner: SessionMemory {
                running_summary: running_summary.unwrap_or_default(),
                ledger,
                turn_index,
                cumulative_raw_tokens,
                stale_fold_count,
            },
        })
    }

    #[getter]
    fn running_summary(&self) -> String {
        self.inner.running_summary.clone()
    }

    #[setter]
    fn set_running_summary(&mut self, running_summary: String) {
        self.inner.running_summary = running_summary;
    }

    #[getter]
    fn ledger(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(Py::new(
            py,
            PyArtifactLedger {
                inner: self.inner.ledger.clone(),
            },
        )?
        .into_any())
    }

    #[setter]
    fn set_ledger(&mut self, ledger: Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.ledger = ledger_value(&ledger)?;
        Ok(())
    }

    #[getter]
    fn turn_index(&self) -> i64 {
        self.inner.turn_index
    }

    #[setter]
    fn set_turn_index(&mut self, turn_index: i64) {
        self.inner.turn_index = turn_index;
    }

    #[getter]
    fn cumulative_raw_tokens(&self) -> i64 {
        self.inner.cumulative_raw_tokens
    }

    #[setter]
    fn set_cumulative_raw_tokens(&mut self, cumulative_raw_tokens: i64) {
        self.inner.cumulative_raw_tokens = cumulative_raw_tokens;
    }

    #[getter]
    fn stale_fold_count(&self) -> i64 {
        self.inner.stale_fold_count
    }

    #[setter]
    fn set_stale_fold_count(&mut self, stale_fold_count: i64) {
        self.inner.stale_fold_count = stale_fold_count;
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.inner.to_value())
    }

    #[classmethod]
    #[pyo3(signature = (data))]
    fn from_dict(cls: &Bound<'_, PyType>, data: Option<Bound<'_, PyAny>>) -> PyResult<Py<Self>> {
        let inner = match data {
            None => SessionMemory::default(),
            Some(obj) if obj.is_none() => SessionMemory::default(),
            Some(obj) => SessionMemory::from_value(Some(&py_to_value(&obj)?)),
        };
        Py::new(cls.py(), Self { inner })
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "SessionMemory(turn_index={}, cumulative_raw_tokens={})",
            self.inner.turn_index, self.inner.cumulative_raw_tokens
        )
    }
}

/// Outcome of a pure [`fold_run`] — assembly only.
#[pyclass(subclass, name = "FoldResult", module = "protocore.runtime.context.session_memory")]
pub(crate) struct PyFoldResult {
    inner: FoldResult,
}

#[pymethods]
impl PyFoldResult {
    #[new]
    #[pyo3(signature = (memory, summary_updated=false, notes=None))]
    fn new(
        memory: Bound<'_, PyAny>,
        summary_updated: bool,
        notes: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let notes = match notes {
            None => IndexMap::new(),
            Some(obj) if obj.is_none() => IndexMap::new(),
            Some(obj) => match py_to_value(&obj)? {
                Value::Object(map) => map.into_iter().collect(),
                _ => IndexMap::new(),
            },
        };
        Ok(Self {
            inner: FoldResult {
                memory: memory_value(&memory)?,
                summary_updated,
                notes,
            },
        })
    }

    #[getter]
    fn memory(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(Py::new(
            py,
            PySessionMemory {
                inner: self.inner.memory.clone(),
            },
        )?
        .into_any())
    }

    #[getter]
    fn summary_updated(&self) -> bool {
        self.inner.summary_updated
    }

    #[getter]
    fn notes(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mapping = PyDict::new(py);
        for (key, value) in &self.inner.notes {
            mapping.set_item(key, json_to_py(py, value)?)?;
        }
        Ok(mapping.into_any().unbind())
    }

    fn __repr__(&self) -> String {
        format!("FoldResult(summary_updated={})", self.inner.summary_updated)
    }
}

/// Build the running-summary fold user message — the summary prompt body.
#[pyfunction]
#[pyo3(name = "build_summary_user_message")]
fn build_summary_user_message_py(
    prev_summary: &str,
    run_messages: Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let messages = messages_from_py(&run_messages)?;
    Ok(session_memory::build_summary_user_message(
        prev_summary,
        &messages,
    ))
}

/// Build the file registry from a run's messages, folding into `base`.
#[pyfunction]
#[pyo3(name = "extract_artifacts")]
#[pyo3(signature = (messages, *, base=None))]
fn extract_artifacts_py(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
    base: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyArtifactLedger>> {
    let messages = messages_from_py(&messages)?;
    let base = match base {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => Some(ledger_value(&obj)?),
    };
    let inner = session_memory::extract_artifacts(&messages, base.as_ref());
    Py::new(py, PyArtifactLedger { inner })
}

/// Render the file registry verbatim as a compact, high-salience block.
#[pyfunction]
#[pyo3(name = "render_ledger")]
fn render_ledger_py(ledger: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(session_memory::render_ledger(&ledger_value(&ledger)?))
}

/// Fold one finished run's messages into `memory` — the update step.
#[pyfunction]
#[pyo3(name = "fold_run")]
fn fold_run_py(
    py: Python<'_>,
    memory: Bound<'_, PyAny>,
    run_messages: Bound<'_, PyAny>,
    new_summary_text: Option<String>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyFoldResult>> {
    let memory = memory_value(&memory)?;
    let messages = messages_from_py(&run_messages)?;
    let snapshot = snapshot_from_py(&rc)?;
    let inner = session_memory::fold_run(
        &memory,
        &messages,
        new_summary_text.as_deref(),
        &snapshot,
    );
    Py::new(py, PyFoldResult { inner })
}

/// Token threshold above which a session needs the running summary.
#[pyfunction]
#[pyo3(name = "summary_fold_threshold_tokens")]
fn summary_fold_threshold_tokens_py(seed_budget: i64, rc: Bound<'_, PyAny>) -> PyResult<i64> {
    let snapshot = snapshot_from_py(&rc)?;
    Ok(session_memory::summary_fold_threshold_tokens(
        seed_budget,
        &snapshot,
    ))
}

/// Whether the running-summary fold is needed for this session.
#[pyfunction]
#[pyo3(name = "running_summary_needed")]
fn running_summary_needed_py(
    cumulative_session_tokens: i64,
    seed_budget: i64,
    rc: Bound<'_, PyAny>,
) -> PyResult<bool> {
    let snapshot = snapshot_from_py(&rc)?;
    Ok(session_memory::running_summary_needed(
        cumulative_session_tokens,
        seed_budget,
        &snapshot,
    ))
}

/// Sum the estimated token cost of a message sequence.
#[pyfunction]
#[pyo3(name = "estimate_messages_tokens")]
fn estimate_messages_tokens_py(messages: Bound<'_, PyAny>, rc: Bound<'_, PyAny>) -> PyResult<i64> {
    let messages = messages_from_py(&messages)?;
    let snapshot = snapshot_from_py(&rc)?;
    Ok(session_memory::estimate_messages_tokens(
        &messages, &snapshot,
    ))
}

/// Bound the one-time catch-up fold's source material to a token budget.
#[pyfunction]
#[pyo3(name = "bound_catchup_source")]
fn bound_catchup_source_py(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
    budget_tokens: i64,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let messages = messages_from_py(&messages)?;
    let snapshot = snapshot_from_py(&rc)?;
    let bounded = session_memory::bound_catchup_source(&messages, budget_tokens, &snapshot);
    let items: Vec<Py<PyAny>> = bounded
        .into_iter()
        .map(|m| message_to_py(py, m))
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, items)?.into_any().unbind())
}

/// Assemble the structured-memory seed to prepend before the new task.
#[pyfunction]
#[pyo3(name = "build_seed")]
fn build_seed_py(
    py: Python<'_>,
    memory: Bound<'_, PyAny>,
    recent_tail: Bound<'_, PyAny>,
    head: Bound<'_, PyAny>,
    budget: i64,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let memory = memory_value(&memory)?;
    let recent_tail = messages_from_py(&recent_tail)?;
    let head = messages_from_py(&head)?;
    let snapshot = snapshot_from_py(&rc)?;
    let seed = session_memory::build_seed(&memory, &recent_tail, &head, budget, &snapshot);
    let items: Vec<Py<PyAny>> = seed
        .into_iter()
        .map(|m| message_to_py(py, m))
        .collect::<PyResult<_>>()?;
    Ok(PyList::new(py, items)?.into_any().unbind())
}

/// What one turn costs, by the tokenizer alone.
#[pyfunction]
#[pyo3(name = "_message_tokens")]
fn message_tokens_py(message: Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(session_memory::_message_tokens(
        &message_from_py(&message)?,
        &snapshot_from_py(rc)?,
    ))
}

/// One turn rendered as source material for a summary, not as a chat to
/// continue. Tool arguments and results are cut to length.
#[pyfunction]
#[pyo3(name = "_serialize_message")]
fn serialize_message_py(message: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(session_memory::_serialize_message(&message_from_py(&message)?))
}

/// The same, over a run of turns.
#[pyfunction]
#[pyo3(name = "_serialize_turns")]
fn serialize_turns_py(messages: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(session_memory::_serialize_turns(&messages_from_py(&messages)?))
}

/// A tool call's arguments as the mapping they decode to.
///
/// A payload that is not one contributes nothing, rather than raising: the
/// call still happened, and the registry simply learns nothing from it.
#[pyfunction]
#[pyo3(name = "_parse_args")]
fn parse_args_py(py: Python<'_>, block: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let arguments_json: String = block
        .getattr("arguments_json")
        .and_then(|value| value.extract())
        .unwrap_or_default();
    crate::compat::json_to_py(
        py,
        &serde_json::Value::Object(session_memory::_parse_args(&arguments_json)),
    )
}

/// The first named key present as a non-empty string.
#[pyfunction]
#[pyo3(name = "_arg_by_keys")]
fn arg_by_keys_py(args: &Bound<'_, PyAny>, keys: Vec<String>) -> PyResult<String> {
    let serde_json::Value::Object(map) = crate::compat::py_to_value(args)? else {
        return Ok(String::new());
    };
    let borrowed: Vec<&str> = keys.iter().map(String::as_str).collect();
    Ok(session_memory::_arg_by_keys(&map, &borrowed))
}

/// Whether a registered tool name is one that writes a file.
#[pyfunction]
#[pyo3(name = "_is_file_write_tool")]
fn is_file_write_tool_py(name: &str) -> bool {
    session_memory::_is_file_write_tool(name)
}

/// Cut the carried summary back to the cap when it has grown past it.
#[pyfunction]
#[pyo3(name = "_cap_running_summary")]
fn cap_running_summary_py(summary: &str, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(session_memory::_cap_running_summary(
        summary,
        &snapshot_from_py(rc)?,
    ))
}

/// The newest turns that fit the budget, opened at a whole tool pair.
#[pyfunction]
#[pyo3(name = "_tail_by_budget")]
fn tail_by_budget_py(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
    budget_tokens: i64,
    rc: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let kept = session_memory::_tail_by_budget(
        &messages_from_py(&messages)?,
        budget_tokens,
        &snapshot_from_py(rc)?,
    );
    let mut out: Vec<Py<PyAny>> = Vec::with_capacity(kept.len());
    for message in kept {
        out.push(message_to_py(py, message)?);
    }
    Ok(pyo3::types::PyList::new(py, out)?.into_any().unbind())
}

/// One turn tagged as carried in from a previous run.
#[pyfunction]
#[pyo3(name = "_tag_seeded")]
fn tag_seeded_py(py: Python<'_>, message: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    message_to_py(py, session_memory::_tag_seeded(&message_from_py(&message)?))
}

/// One synthetic seed block tagged as both a carried turn and a reference.
#[pyfunction]
#[pyo3(name = "_tag_seeded_reference")]
fn tag_seeded_reference_py(py: Python<'_>, message: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    message_to_py(
        py,
        session_memory::_tag_seeded_reference(&message_from_py(&message)?),
    )
}

/// The running summary as the turn that carries it into the next run.
#[pyfunction]
#[pyo3(name = "_summary_message")]
fn summary_message_py(py: Python<'_>, running_summary: &str) -> PyResult<Py<PyAny>> {
    message_to_py(py, session_memory::_summary_message(running_summary))
}

/// The artifact ledger as the turn that carries it into the next run.
#[pyfunction]
#[pyo3(name = "_ledger_message")]
fn ledger_message_py(py: Python<'_>, ledger_text: &str) -> PyResult<Py<PyAny>> {
    message_to_py(py, session_memory::_ledger_message(ledger_text))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "session_memory",
        "protocore._native.runtime.context.session_memory",
    )?;
    m.add("END_OF_SUMMARY_MARKER", END_OF_SUMMARY_MARKER)?;
    m.add("SUMMARY_SYSTEM", SUMMARY_SYSTEM)?;
    m.add_class::<PyArtifactLedger>()?;
    m.add_class::<PySessionMemory>()?;
    m.add_class::<PyFoldResult>()?;
    m.add_function(wrap_pyfunction!(build_summary_user_message_py, &m)?)?;
    m.add_function(wrap_pyfunction!(extract_artifacts_py, &m)?)?;
    m.add_function(wrap_pyfunction!(render_ledger_py, &m)?)?;
    m.add_function(wrap_pyfunction!(fold_run_py, &m)?)?;
    m.add_function(wrap_pyfunction!(summary_fold_threshold_tokens_py, &m)?)?;
    m.add_function(wrap_pyfunction!(running_summary_needed_py, &m)?)?;
    m.add_function(wrap_pyfunction!(estimate_messages_tokens_py, &m)?)?;
    m.add_function(wrap_pyfunction!(bound_catchup_source_py, &m)?)?;
    m.add_function(wrap_pyfunction!(build_seed_py, &m)?)?;
    for function in [
        wrap_pyfunction!(message_tokens_py, &m)?,
        wrap_pyfunction!(serialize_message_py, &m)?,
        wrap_pyfunction!(serialize_turns_py, &m)?,
        wrap_pyfunction!(parse_args_py, &m)?,
        wrap_pyfunction!(arg_by_keys_py, &m)?,
        wrap_pyfunction!(is_file_write_tool_py, &m)?,
        wrap_pyfunction!(cap_running_summary_py, &m)?,
        wrap_pyfunction!(tail_by_budget_py, &m)?,
        wrap_pyfunction!(tag_seeded_py, &m)?,
        wrap_pyfunction!(tag_seeded_reference_py, &m)?,
        wrap_pyfunction!(summary_message_py, &m)?,
        wrap_pyfunction!(ledger_message_py, &m)?,
    ] {
        m.add_function(function)?;
    }
    m.add(
        "_FILE_WRITE_TOOLS",
        pyo3::types::PyFrozenSet::new(m.py(), session_memory::FILE_WRITE_TOOLS)?,
    )?;
    m.add(
        "_PATH_ARG_KEYS",
        pyo3::types::PyTuple::new(m.py(), session_memory::PATH_ARG_KEYS)?,
    )?;
    m.add(
        "_CONTENT_ARG_KEYS",
        pyo3::types::PyTuple::new(m.py(), session_memory::CONTENT_ARG_KEYS)?,
    )?;
    m.add("_MAX_FILES", session_memory::MAX_FILES)?;
    m.add(
        "_CONTENT_SNAPSHOT_MAX_CHARS",
        session_memory::CONTENT_SNAPSHOT_MAX_CHARS,
    )?;
    m.add(
        "_SERIALIZE_TOOL_ARGS_MAX_CHARS",
        session_memory::SERIALIZE_TOOL_ARGS_MAX_CHARS,
    )?;
    m.add(
        "_SERIALIZE_TOOL_RESULT_MAX_CHARS",
        session_memory::SERIALIZE_TOOL_RESULT_MAX_CHARS,
    )?;
    Ok(())
}
