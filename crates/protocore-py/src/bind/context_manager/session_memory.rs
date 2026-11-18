// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.context.session_memory`.
//!
//! `ArtifactLedger` and `SessionMemory` are mutable slotted dataclasses of
//! the pin: their fields hold the Python objects assigned to them (a caller
//! appends to `ledger.files` and sees it), and their methods read those
//! objects as the pin's do. The functions read the fields into the crate's
//! values, compute there, and answer with new objects; a message a function
//! hands back unchanged is the caller's own object.

use pyo3::PyClass;
use pyo3::prelude::*;
use pyo3::pyclass::CompareOp;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple, PyType};

use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::runtime::context::session_memory as sm;

use std::sync::Arc;

use protocore::contracts::types::{
    COMPACTION_REFERENCE_METADATA_KEY, SESSION_HISTORY_SEED_METADATA_KEY,
};

use super::common::{HostHistory, message_of, message_to_py, messages_of};
use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;
use crate::types::pydantic::json_to_py;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.context.session_memory";

fn roles_of(roles: Option<PyRef<'_, PyToolRoleMap>>) -> ToolRoleMap {
    roles.map(|r| r.inner.clone()).unwrap_or_default()
}

/// `repr(a) == repr(b)`-free equality of two field tuples.
fn fields_eq(py: Python<'_>, a: &[&Py<PyAny>], b: &[&Py<PyAny>]) -> PyResult<bool> {
    let a = PyTuple::new(py, a.iter().map(|v| v.bind(py)))?;
    let b = PyTuple::new(py, b.iter().map(|v| v.bind(py)))?;
    a.eq(b)
}

fn richcmp<T: PyClass>(
    slf: &Bound<'_, T>,
    other: &Bound<'_, PyAny>,
    op: CompareOp,
    fields: impl Fn(&T) -> Vec<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    let py = slf.py();
    if !matches!(op, CompareOp::Eq | CompareOp::Ne) || !other.get_type().is(slf.as_any().get_type())
    {
        return Ok(py.NotImplemented());
    }
    let Ok(other) = other.cast::<T>() else {
        return Ok(py.NotImplemented());
    };
    let mine = fields(&slf.borrow());
    let theirs = fields(&other.borrow());
    let equal = fields_eq(
        py,
        &mine.iter().collect::<Vec<_>>(),
        &theirs.iter().collect::<Vec<_>>(),
    )?;
    let answer = if matches!(op, CompareOp::Eq) {
        equal
    } else {
        !equal
    };
    Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
}

// ---- ArtifactLedger -----------------------------------------------------------

/// Structured file registry built only from parsed tool-call arguments.
#[pyclass(
    name = "ArtifactLedger",
    module = "protocore.runtime.context.session_memory",
    subclass
)]
pub(crate) struct PyArtifactLedger {
    #[pyo3(get, set)]
    files: Py<PyAny>,
    #[pyo3(get, set)]
    content: Py<PyAny>,
}

crate::gc::gc_class!(PyArtifactLedger {
    traverse: [files, content]
});

impl PyArtifactLedger {
    fn make(py: Python<'_>, ledger: &sm::ArtifactLedger) -> PyResult<Py<Self>> {
        let content = PyDict::new(py);
        for (k, v) in &ledger.content {
            content.set_item(k, v)?;
        }
        Py::new(
            py,
            Self {
                files: PyList::new(py, &ledger.files)?.into_any().unbind(),
                content: content.into_any().unbind(),
            },
        )
    }
}

/// The crate's registry read off a ledger object (`list(files)`,
/// `dict(content)`).
fn ledger_of(obj: &Bound<'_, PyAny>) -> PyResult<sm::ArtifactLedger> {
    let mut ledger = sm::ArtifactLedger::default();
    for f in obj.getattr("files")?.try_iter()? {
        ledger.files.push(f?.extract()?);
    }
    for item in obj.getattr("content")?.call_method0("items")?.try_iter()? {
        let (k, v): (String, String) = item?.extract()?;
        ledger.content.insert(k, v);
    }
    Ok(ledger)
}

#[pymethods]
impl PyArtifactLedger {
    #[new]
    #[pyo3(signature = (files=None, content=None))]
    fn new(py: Python<'_>, files: Option<Py<PyAny>>, content: Option<Py<PyAny>>) -> Self {
        Self {
            files: files.unwrap_or_else(|| PyList::empty(py).into_any().unbind()),
            content: content.unwrap_or_else(|| PyDict::new(py).into_any().unbind()),
        }
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, ["files", "content"])?.unbind())
    }

    #[classattr]
    const __hash__: Option<Py<PyAny>> = None;

    fn is_empty(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(!self.files.bind(py).is_truthy()?)
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item(
            "files",
            PyList::new(
                py,
                self.files
                    .bind(py)
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,
        )?;
        let content = PyDict::new(py);
        content.call_method1("update", (self.content.bind(py),))?;
        out.set_item("content", content)?;
        Ok(out)
    }

    #[classmethod]
    fn from_dict(cls: &Bound<'_, PyType>, data: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let Some(data) = data.filter(|d| d.is_truthy().unwrap_or(false)) else {
            return Ok(cls.call0()?.unbind());
        };
        let builtins = py.import("builtins")?;
        let str_ = builtins.getattr("str")?;
        let files = PyList::empty(py);
        let given = data.call_method1("get", ("files",))?;
        if given.is_truthy()? {
            for f in given.try_iter()? {
                files.append(str_.call1((f?,))?)?;
            }
        }
        let content = data.call_method1("get", ("content",))?;
        let mapping = PyDict::new(py);
        if content.is_truthy()?
            && let Ok(content) = content.cast::<PyDict>()
        {
            for (k, v) in content.iter() {
                mapping.set_item(str_.call1((k,))?, str_.call1((v,))?)?;
            }
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("files", files)?;
        kwargs.set_item("content", mapping)?;
        Ok(cls.call((), Some(&kwargs))?.unbind())
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        richcmp(slf, other, op, |s| {
            vec![s.files.clone_ref(py), s.content.clone_ref(py)]
        })
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "ArtifactLedger(files={}, content={})",
            self.files.bind(py).repr()?,
            self.content.bind(py).repr()?
        ))
    }
}

// ---- SessionMemory ------------------------------------------------------------

/// The durable, per-session structured memory carried across runs.
#[pyclass(
    name = "SessionMemory",
    module = "protocore.runtime.context.session_memory",
    subclass
)]
pub(crate) struct PySessionMemory {
    #[pyo3(get, set)]
    running_summary: Py<PyAny>,
    #[pyo3(get, set)]
    ledger: Py<PyAny>,
    #[pyo3(get, set)]
    turn_index: Py<PyAny>,
    #[pyo3(get, set)]
    cumulative_raw_tokens: Py<PyAny>,
    #[pyo3(get, set)]
    stale_fold_count: Py<PyAny>,
}

crate::gc::gc_class!(PySessionMemory {
    traverse: [
        running_summary,
        ledger,
        turn_index,
        cumulative_raw_tokens,
        stale_fold_count
    ]
});

const MEMORY_FIELDS: [&str; 5] = [
    "running_summary",
    "ledger",
    "turn_index",
    "cumulative_raw_tokens",
    "stale_fold_count",
];

impl PySessionMemory {
    fn fields(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        vec![
            self.running_summary.clone_ref(py),
            self.ledger.clone_ref(py),
            self.turn_index.clone_ref(py),
            self.cumulative_raw_tokens.clone_ref(py),
            self.stale_fold_count.clone_ref(py),
        ]
    }

    fn make(py: Python<'_>, memory: &sm::SessionMemory) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                running_summary: PyString::new(py, &memory.running_summary)
                    .into_any()
                    .unbind(),
                ledger: PyArtifactLedger::make(py, &memory.ledger)?.into_any(),
                turn_index: memory.turn_index.into_pyobject(py)?.into_any().unbind(),
                cumulative_raw_tokens: memory
                    .cumulative_raw_tokens
                    .into_pyobject(py)?
                    .into_any()
                    .unbind(),
                stale_fold_count: memory
                    .stale_fold_count
                    .into_pyobject(py)?
                    .into_any()
                    .unbind(),
            },
        )
    }
}

fn memory_of(obj: &Bound<'_, PyAny>) -> PyResult<sm::SessionMemory> {
    Ok(sm::SessionMemory {
        running_summary: obj.getattr("running_summary")?.extract()?,
        ledger: ledger_of(&obj.getattr("ledger")?)?,
        turn_index: obj.getattr("turn_index")?.extract()?,
        cumulative_raw_tokens: obj.getattr("cumulative_raw_tokens")?.extract()?,
        stale_fold_count: obj.getattr("stale_fold_count")?.extract()?,
    })
}

#[pymethods]
impl PySessionMemory {
    #[new]
    #[pyo3(signature = (running_summary=None, ledger=None, turn_index=None, cumulative_raw_tokens=None, stale_fold_count=None))]
    fn new(
        py: Python<'_>,
        running_summary: Option<Py<PyAny>>,
        ledger: Option<Py<PyAny>>,
        turn_index: Option<Py<PyAny>>,
        cumulative_raw_tokens: Option<Py<PyAny>>,
        stale_fold_count: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let zero = || -> PyResult<Py<PyAny>> { Ok(0i64.into_pyobject(py)?.into_any().unbind()) };
        Ok(Self {
            running_summary: running_summary
                .unwrap_or_else(|| PyString::new(py, "").into_any().unbind()),
            ledger: match ledger {
                Some(l) => l,
                None => Py::new(py, PyArtifactLedger::new(py, None, None))?.into_any(),
            },
            turn_index: match turn_index {
                Some(v) => v,
                None => zero()?,
            },
            cumulative_raw_tokens: match cumulative_raw_tokens {
                Some(v) => v,
                None => zero()?,
            },
            stale_fold_count: match stale_fold_count {
                Some(v) => v,
                None => zero()?,
            },
        })
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, MEMORY_FIELDS)?.unbind())
    }

    #[classattr]
    const __hash__: Option<Py<PyAny>> = None;

    fn is_empty(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self.turn_index.bind(py).eq(0)?
            && !self.running_summary.bind(py).is_truthy()?
            && self.ledger.bind(py).call_method0("is_empty")?.is_truthy()?
            && self.cumulative_raw_tokens.bind(py).eq(0)?)
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("running_summary", self.running_summary.bind(py))?;
        out.set_item("ledger", self.ledger.bind(py).call_method0("to_dict")?)?;
        out.set_item("turn_index", self.turn_index.bind(py))?;
        out.set_item("cumulative_raw_tokens", self.cumulative_raw_tokens.bind(py))?;
        out.set_item("stale_fold_count", self.stale_fold_count.bind(py))?;
        Ok(out)
    }

    #[classmethod]
    fn from_dict(cls: &Bound<'_, PyType>, data: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let Some(data) = data.filter(|d| d.is_truthy().unwrap_or(false)) else {
            return Ok(cls.call0()?.unbind());
        };
        let builtins = py.import("builtins")?;
        fn or<'py>(
            data: &Bound<'py, PyAny>,
            key: &str,
            fallback: Bound<'py, PyAny>,
        ) -> PyResult<Bound<'py, PyAny>> {
            let v = data.call_method1("get", (key,))?;
            Ok(if v.is_truthy()? { v } else { fallback })
        }
        let empty = PyString::new(py, "").into_any();
        let zero = 0i64.into_pyobject(py)?.into_any();
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "running_summary",
            builtins
                .getattr("str")?
                .call1((or(data, "running_summary", empty)?,))?,
        )?;
        let ledger_class = facade_attr(py, MODULE, "ArtifactLedger")?;
        kwargs.set_item(
            "ledger",
            ledger_class.call_method1("from_dict", (data.call_method1("get", ("ledger",))?,))?,
        )?;
        let int = builtins.getattr("int")?;
        for key in ["turn_index", "cumulative_raw_tokens", "stale_fold_count"] {
            kwargs.set_item(key, int.call1((or(data, key, zero.clone())?,))?)?;
        }
        Ok(cls.call((), Some(&kwargs))?.unbind())
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        richcmp(slf, other, op, |s| s.fields(py))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let parts = MEMORY_FIELDS
            .iter()
            .zip(self.fields(py))
            .map(|(name, value)| Ok(format!("{name}={}", value.bind(py).repr()?)))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(format!("SessionMemory({})", parts.join(", ")))
    }
}

// ---- FoldResult ---------------------------------------------------------------

const FOLD_FIELDS: [&str; 3] = ["memory", "summary_updated", "notes"];

/// Outcome of `fold_run` (assembly only).
#[pyclass(
    name = "FoldResult",
    module = "protocore.runtime.context.session_memory",
    subclass
)]
pub(crate) struct PyFoldResult {
    #[pyo3(get, set)]
    memory: Py<PyAny>,
    #[pyo3(get, set)]
    summary_updated: Py<PyAny>,
    #[pyo3(get, set)]
    notes: Py<PyAny>,
}

crate::gc::gc_class!(PyFoldResult {
    traverse: [memory, summary_updated, notes]
});

impl PyFoldResult {
    fn fields(&self, py: Python<'_>) -> Vec<Py<PyAny>> {
        vec![
            self.memory.clone_ref(py),
            self.summary_updated.clone_ref(py),
            self.notes.clone_ref(py),
        ]
    }
}

#[pymethods]
impl PyFoldResult {
    #[new]
    #[pyo3(signature = (memory, summary_updated=None, notes=None))]
    fn new(
        py: Python<'_>,
        memory: Py<PyAny>,
        summary_updated: Option<Py<PyAny>>,
        notes: Option<Py<PyAny>>,
    ) -> Self {
        Self {
            memory,
            summary_updated: summary_updated
                .unwrap_or_else(|| PyBool::new(py, false).to_owned().into_any().unbind()),
            notes: notes.unwrap_or_else(|| PyDict::new(py).into_any().unbind()),
        }
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, FOLD_FIELDS)?.unbind())
    }

    #[classattr]
    const __hash__: Option<Py<PyAny>> = None;

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        super::common::fields_richcmp(slf, other, op, |s, py| s.fields(py))
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        super::common::fields_repr(py, "FoldResult", &FOLD_FIELDS, &self.fields(py))
    }
}

// ---- functions ----------------------------------------------------------------

#[pyfunction]
fn build_summary_user_message(
    prev_summary: &str,
    run_messages: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    Ok(sm::build_summary_user_message(
        prev_summary,
        &messages_of(run_messages)?,
    ))
}

#[pyfunction]
#[pyo3(signature = (messages, *, base=None, roles=None))]
fn extract_artifacts(
    py: Python<'_>,
    messages: &Bound<'_, PyAny>,
    base: Option<&Bound<'_, PyAny>>,
    roles: Option<PyRef<'_, PyToolRoleMap>>,
) -> PyResult<Py<PyArtifactLedger>> {
    let base = match base {
        Some(b) if !b.is_none() => Some(ledger_of(b)?),
        _ => None,
    };
    let ledger = sm::extract_artifacts(&messages_of(messages)?, base.as_ref(), &roles_of(roles));
    PyArtifactLedger::make(py, &ledger)
}

#[pyfunction]
fn render_ledger(ledger: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(sm::render_ledger(&ledger_of(ledger)?))
}

#[pyfunction]
#[pyo3(signature = (memory, run_messages, new_summary_text, rc, roles=None))]
fn fold_run(
    py: Python<'_>,
    memory: &Bound<'_, PyAny>,
    run_messages: &Bound<'_, PyAny>,
    new_summary_text: Option<&str>,
    rc: &Bound<'_, PyAny>,
    roles: Option<PyRef<'_, PyToolRoleMap>>,
) -> PyResult<Py<PyAny>> {
    let result = sm::fold_run(
        &memory_of(memory)?,
        &messages_of(run_messages)?,
        new_summary_text,
        &*snapshot_of(rc)?,
        &roles_of(roles),
    );
    let notes = PyDict::new(py);
    for (k, v) in &result.notes {
        notes.set_item(k, v)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("memory", PySessionMemory::make(py, &result.memory)?)?;
    kwargs.set_item("summary_updated", result.summary_updated)?;
    kwargs.set_item("notes", notes)?;
    Ok(facade_attr(py, MODULE, "FoldResult")?
        .call((), Some(&kwargs))?
        .unbind())
}

#[pyfunction]
fn summary_fold_threshold_tokens(seed_budget: i64, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(sm::summary_fold_threshold_tokens(
        seed_budget,
        &*snapshot_of(rc)?,
    ))
}

#[pyfunction]
fn running_summary_needed(
    cumulative_session_tokens: i64,
    seed_budget: i64,
    rc: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    Ok(sm::running_summary_needed(
        cumulative_session_tokens,
        seed_budget,
        &*snapshot_of(rc)?,
    ))
}

#[pyfunction]
fn bound_catchup_source<'py>(
    py: Python<'py>,
    messages: &Bound<'py, PyAny>,
    budget_tokens: i64,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let history = HostHistory::read(messages)?;
    let view = sm::bound_catchup_source(&history.messages, budget_tokens, &*snapshot_of(rc)?);
    PyList::new(py, history.answer(py, &view)?)
}

#[pyfunction]
fn build_seed<'py>(
    py: Python<'py>,
    memory: &Bound<'py, PyAny>,
    recent_tail: &Bound<'py, PyAny>,
    head: &Bound<'py, PyAny>,
    budget: i64,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let seed = sm::build_seed(
        &memory_of(memory)?,
        &messages_of(recent_tail)?,
        &messages_of(head)?,
        budget,
        &*snapshot_of(rc)?,
    );
    PyList::new(
        py,
        seed.iter()
            .map(|m| message_to_py(py, m))
            .collect::<PyResult<Vec<_>>>()?,
    )
}

// ---- the module's private helpers --------------------------------------------

/// `_serialize_message(message)`.
#[pyfunction]
fn _serialize_message(message: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(sm::serialize_message(&*message_of(message)?))
}

/// `_serialize_turns(messages)`.
#[pyfunction]
fn _serialize_turns(messages: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(sm::serialize_turns(&messages_of(messages)?))
}

/// `_parse_args(block)`: a new dict on every call; an `arguments_json` that
/// is not text is the pin's `{}`.
#[pyfunction]
fn _parse_args(py: Python<'_>, block: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let arguments = block.getattr("arguments_json")?;
    let parsed = match arguments.extract::<&str>() {
        Ok(text) => sm::parse_args(text),
        Err(_) => serde_json::Value::Object(serde_json::Map::new()),
    };
    json_to_py(py, &parsed)
}

/// `_is_file_write_tool(name, roles)`.
#[pyfunction]
fn _is_file_write_tool(name: &str, roles: PyRef<'_, PyToolRoleMap>) -> bool {
    sm::is_file_write_tool(name, &roles.inner)
}

/// `_cap_running_summary(summary, rc)`.
#[pyfunction]
fn _cap_running_summary(summary: &str, rc: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(sm::cap_running_summary(summary, &*snapshot_of(rc)?))
}

/// `_tail_by_budget(messages, budget_tokens, rc)`: the caller's own objects.
#[pyfunction]
fn _tail_by_budget<'py>(
    py: Python<'py>,
    messages: &Bound<'py, PyAny>,
    budget_tokens: i64,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let history = HostHistory::read(messages)?;
    let view = sm::tail_by_budget(&history.messages, budget_tokens, &*snapshot_of(rc)?);
    PyList::new(py, history.answer(py, &view)?)
}

/// `message.model_copy(update={"metadata": {**message.metadata, key: True, ...}})`:
/// a copy of the caller's own object, of its own class, with the flags set.
fn flagged<'py>(message: &Bound<'py, PyAny>, keys: &[&str]) -> PyResult<Bound<'py, PyAny>> {
    let py = message.py();
    let metadata = PyDict::new(py);
    metadata.update(
        message
            .getattr("metadata")?
            .cast::<pyo3::types::PyMapping>()?,
    )?;
    for key in keys {
        metadata.set_item(*key, true)?;
    }
    let update = PyDict::new(py);
    update.set_item("metadata", metadata)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    message.call_method("model_copy", (), Some(&kwargs))
}

/// `_tag_seeded(message)`.
#[pyfunction]
fn _tag_seeded<'py>(message: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    flagged(message, &[SESSION_HISTORY_SEED_METADATA_KEY])
}

/// `_tag_seeded_reference(message)`.
#[pyfunction]
fn _tag_seeded_reference<'py>(message: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    flagged(
        message,
        &[
            SESSION_HISTORY_SEED_METADATA_KEY,
            COMPACTION_REFERENCE_METADATA_KEY,
        ],
    )
}

/// `_summary_message(running_summary)`.
#[pyfunction]
fn _summary_message(py: Python<'_>, running_summary: &str) -> PyResult<Py<PyAny>> {
    message_to_py(py, &Arc::new(sm::summary_message(running_summary)))
}

/// `_ledger_message(ledger_text)`.
#[pyfunction]
fn _ledger_message(py: Python<'_>, ledger_text: &str) -> PyResult<Py<PyAny>> {
    message_to_py(py, &Arc::new(sm::ledger_message(ledger_text)))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PyArtifactLedger>()?;
    ns.add_class::<PySessionMemory>()?;
    ns.add_class::<PyFoldResult>()?;
    ns.add("END_OF_SUMMARY_MARKER", sm::END_OF_SUMMARY_MARKER)?;
    ns.add("SUMMARY_SYSTEM", sm::SUMMARY_SYSTEM)?;
    ns.add("_MAX_FILES", sm::MAX_FILES)?;
    ns.add(
        "_CONTENT_SNAPSHOT_MAX_CHARS",
        sm::CONTENT_SNAPSHOT_MAX_CHARS,
    )?;
    ns.add(
        "_SERIALIZE_TOOL_ARGS_MAX_CHARS",
        sm::SERIALIZE_TOOL_ARGS_MAX_CHARS,
    )?;
    ns.add(
        "_SERIALIZE_TOOL_RESULT_MAX_CHARS",
        sm::SERIALIZE_TOOL_RESULT_MAX_CHARS,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(build_summary_user_message, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(extract_artifacts, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(render_ledger, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(fold_run, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(summary_fold_threshold_tokens, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(running_summary_needed, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(bound_catchup_source, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(build_seed, &ns)?)?;
    for function in [
        wrap_pyfunction!(_serialize_message, &ns)?,
        wrap_pyfunction!(_serialize_turns, &ns)?,
        wrap_pyfunction!(_parse_args, &ns)?,
        wrap_pyfunction!(_is_file_write_tool, &ns)?,
        wrap_pyfunction!(_cap_running_summary, &ns)?,
        wrap_pyfunction!(_tail_by_budget, &ns)?,
        wrap_pyfunction!(_tag_seeded, &ns)?,
        wrap_pyfunction!(_tag_seeded_reference, &ns)?,
        wrap_pyfunction!(_summary_message, &ns)?,
        wrap_pyfunction!(_ledger_message, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
