// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.compact_checkpoint`: `CompactCheckpoint` and the
//! functions that build and apply one.
//!
//! The checkpoint is a mutable slotted dataclass of the pin; its fields hold
//! whatever Python objects they are given, as the reference's do, and
//! `to_dict` / `from_dict` follow the reference's rules over those objects.
//! What the history decides (the retained index, the file-op facts) is the
//! crate's; the retained tail of `apply_checkpoint` is the caller's own
//! message objects.

use protocore::contracts::types::COMPACTION_SUMMARY_METADATA_KEY;
use protocore::runtime::compact_checkpoint::{
    DEFAULT_CHECKPOINT_REASON, build_checkpoint as core_build, collect_file_op_facts as core_facts,
    overflow_should_compact as core_overflow, retained_start, tracked_tool_names as core_tracked,
};
use pyo3::exceptions::PyIndexError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PyTuple};

use super::convert::history_of;
use super::dataclass::{self, FieldDefault};
use super::trim::role_map;
use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.compact_checkpoint";

#[pyclass(
    name = "CompactCheckpoint",
    module = "protocore.runtime.compact_checkpoint"
)]
pub(crate) struct PyCompactCheckpoint {
    #[pyo3(get, set)]
    entry_id: Py<PyAny>,
    #[pyo3(get, set)]
    summary: Py<PyAny>,
    #[pyo3(get, set)]
    retained_from_index: Py<PyAny>,
    #[pyo3(get, set)]
    file_op_facts: Py<PyAny>,
    #[pyo3(get, set)]
    instructions: Py<PyAny>,
    #[pyo3(get, set)]
    reason: Py<PyAny>,
}

impl PyCompactCheckpoint {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.entry_id.bind(py),
                self.summary.bind(py),
                self.retained_from_index.bind(py),
                self.file_op_facts.bind(py),
                self.instructions.bind(py),
                self.reason.bind(py),
            ],
        )
    }
}

fn obj<'py, T>(py: Python<'py>, value: T) -> PyResult<Py<PyAny>>
where
    T: IntoPyObject<'py>,
    PyErr: From<T::Error>,
{
    use pyo3::BoundObject;
    Ok(value.into_pyobject(py)?.into_any().unbind())
}

#[pymethods]
impl PyCompactCheckpoint {
    #[new]
    #[pyo3(signature = (entry_id, summary, retained_from_index, file_op_facts = None, instructions = None, reason = None))]
    fn new(
        py: Python<'_>,
        entry_id: Py<PyAny>,
        summary: Py<PyAny>,
        retained_from_index: Py<PyAny>,
        file_op_facts: Option<Py<PyAny>>,
        instructions: Option<Py<PyAny>>,
        reason: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            entry_id,
            summary,
            retained_from_index,
            file_op_facts: match file_op_facts {
                Some(v) => v,
                None => PyList::empty(py).into_any().unbind(),
            },
            instructions: match instructions {
                Some(v) => v,
                None => obj(py, "")?,
            },
            reason: match reason {
                Some(v) => v,
                None => obj(py, DEFAULT_CHECKPOINT_REASON)?,
            },
        })
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("entry_id", self.entry_id.bind(py))?;
        out.set_item("summary", self.summary.bind(py))?;
        out.set_item("retained_from_index", self.retained_from_index.bind(py))?;
        out.set_item(
            "file_op_facts",
            PyList::new(
                py,
                self.file_op_facts
                    .bind(py)
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,
        )?;
        out.set_item("instructions", self.instructions.bind(py))?;
        out.set_item("reason", self.reason.bind(py))?;
        Ok(out)
    }

    /// Read back a checkpoint this class wrote.
    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        raw: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let get = |key: &str| raw.call_method1("get", (key,));
        let get_or = |key: &str, default: &str| raw.call_method1("get", (key, default));
        let raw_index = get("retained_from_index")?;
        let index = if raw_index.is_instance_of::<PyInt>() && !raw_index.is_instance_of::<PyBool>()
        {
            raw_index
        } else {
            0i64.into_pyobject(py)?.into_any()
        };
        let facts = get("file_op_facts")?;
        let facts = if facts.is_instance_of::<PyList>() {
            let strs: Vec<Bound<'py, PyAny>> = facts
                .try_iter()?
                .map(|fact| Ok(fact?.str()?.into_any()))
                .collect::<PyResult<_>>()?;
            PyList::new(py, strs)?
        } else {
            PyList::empty(py)
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("entry_id", get_or("entry_id", "")?.str()?)?;
        kwargs.set_item("summary", get_or("summary", "")?.str()?)?;
        kwargs.set_item("retained_from_index", index)?;
        kwargs.set_item("file_op_facts", facts)?;
        kwargs.set_item("instructions", get_or("instructions", "")?.str()?)?;
        kwargs.set_item(
            "reason",
            get_or("reason", DEFAULT_CHECKPOINT_REASON)?.str()?,
        )?;
        cls.call((), Some(&kwargs))
    }

    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let equal = slf.borrow().fields(py)?.eq(other.borrow().fields(py)?)?;
        obj(py, equal)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "CompactCheckpoint(entry_id={}, summary={}, retained_from_index={}, file_op_facts={}, instructions={}, reason={})",
            self.entry_id.bind(py).repr()?,
            self.summary.bind(py).repr()?,
            self.retained_from_index.bind(py).repr()?,
            self.file_op_facts.bind(py).repr()?,
            self.instructions.bind(py).repr()?,
            self.reason.bind(py).repr()?
        ))
    }
}

fn strings(items: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    items
        .try_iter()?
        .map(|item| item?.extract::<String>())
        .collect()
}

/// The tool calls whose bare fact must outlive compaction.
#[pyfunction]
#[pyo3(signature = (rc, roles = None))]
fn tracked_tool_names<'py>(
    py: Python<'py>,
    rc: &Bound<'py, PyAny>,
    roles: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyTuple>> {
    let snapshot = snapshot_of(rc)?;
    let roles = role_map(roles)?;
    PyTuple::new(py, core_tracked(&snapshot, &roles))
}

/// Keep one line per tracked tool call so the bare fact outlives compaction.
#[pyfunction]
#[pyo3(signature = (history, tracked_tool_names = None))]
fn collect_file_op_facts(
    history: &Bound<'_, PyAny>,
    tracked_tool_names: Option<&Bound<'_, PyAny>>,
) -> PyResult<Vec<String>> {
    let tracked = match tracked_tool_names {
        Some(names) => strings(names)?,
        None => Vec::new(),
    };
    let (_, snapshot) = history_of(history)?;
    Ok(core_facts(snapshot.iter(), &tracked))
}

#[pyfunction]
#[pyo3(signature = (history, *, keep_recent_turns, instructions, reason, enabled, tracked_tool_names = None))]
fn build_checkpoint(
    py: Python<'_>,
    history: &Bound<'_, PyAny>,
    keep_recent_turns: i64,
    instructions: &str,
    reason: &str,
    enabled: bool,
    tracked_tool_names: Option<&Bound<'_, PyAny>>,
) -> PyResult<Option<PyCompactCheckpoint>> {
    if !enabled {
        return Ok(None);
    }
    let tracked = match tracked_tool_names {
        Some(names) => strings(names)?,
        None => Vec::new(),
    };
    let (_, snapshot) = history_of(history)?;
    let built = core_build(
        &snapshot,
        keep_recent_turns,
        instructions,
        reason,
        enabled,
        &tracked,
    )
    .map_err(|_| PyIndexError::new_err("list index out of range"))?;
    let Some(ckpt) = built else {
        return Ok(None);
    };
    Ok(Some(PyCompactCheckpoint {
        entry_id: obj(py, ckpt.entry_id)?,
        summary: obj(py, ckpt.summary)?,
        retained_from_index: obj(py, ckpt.retained_from_index)?,
        file_op_facts: PyList::new(py, ckpt.file_op_facts)?.into_any().unbind(),
        instructions: obj(py, ckpt.instructions)?,
        reason: obj(py, ckpt.reason)?,
    }))
}

/// Next LLM request: summary + file-op facts + retained tail. Persist is untouched.
#[pyfunction]
fn apply_checkpoint<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    checkpoint: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let items: Vec<Bound<'py, PyAny>> = history.try_iter()?.collect::<PyResult<_>>()?;
    if checkpoint.is_none() {
        return PyList::new(py, items);
    }
    let retained: i64 = checkpoint.getattr("retained_from_index")?.extract()?;
    let start = retained_start(items.len(), retained);
    let mut body: String = checkpoint.getattr("summary")?.extract()?;
    let facts = strings(&checkpoint.getattr("file_op_facts")?)?;
    if !facts.is_empty() {
        body.push_str("\nfile-ops:\n");
        body.push_str(&facts.join("\n"));
    }
    let types = "protocore.contracts.types";
    let block_kwargs = PyDict::new(py);
    block_kwargs.set_item("text", body)?;
    let block = facade_attr(py, types, "TextBlock")?.call((), Some(&block_kwargs))?;
    let metadata = PyDict::new(py);
    metadata.set_item(COMPACTION_SUMMARY_METADATA_KEY, true)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "role",
        facade_attr(py, types, "MessageRole")?.getattr("user")?,
    )?;
    kwargs.set_item("content_blocks", PyList::new(py, [block])?)?;
    kwargs.set_item("metadata", metadata)?;
    let summary = facade_attr(py, types, "Message")?.call((), Some(&kwargs))?;
    let out = PyList::new(py, [summary])?;
    for item in &items[start..] {
        out.append(item)?;
    }
    Ok(out)
}

#[pyfunction]
#[pyo3(signature = (*, used_tokens, window, rc))]
fn overflow_should_compact(used_tokens: i64, window: i64, rc: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core_overflow(used_tokens, window, &*snapshot_of(rc)?))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    let class = py.get_type::<PyCompactCheckpoint>();
    dataclass::shape(
        py,
        &class,
        &[
            ("entry_id", "str", FieldDefault::None),
            ("summary", "str", FieldDefault::None),
            ("retained_from_index", "int", FieldDefault::None),
            ("file_op_facts", "list[str]", FieldDefault::List),
            ("instructions", "str", FieldDefault::Value(obj(py, "")?)),
            (
                "reason",
                "str",
                FieldDefault::Value(obj(py, DEFAULT_CHECKPOINT_REASON)?),
            ),
        ],
        false,
    )?;
    // eq=True without frozen: instances are unhashable, as the pin's are.
    class.setattr("__hash__", py.None())?;
    ns.add("CompactCheckpoint", class)?;
    for function in [
        wrap_pyfunction!(tracked_tool_names, &ns)?,
        wrap_pyfunction!(collect_file_op_facts, &ns)?,
        wrap_pyfunction!(build_checkpoint, &ns)?,
        wrap_pyfunction!(apply_checkpoint, &ns)?,
        wrap_pyfunction!(overflow_should_compact, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
