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
    CompactCheckpoint, DEFAULT_CHECKPOINT_REASON, SharedCheckpoint, build_checkpoint as core_build,
    collect_file_op_facts as core_facts, overflow_should_compact as core_overflow, retained_start,
    tracked_tool_names as core_tracked,
};
use pyo3::exceptions::PyIndexError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PyString, PyTuple};

use super::convert::history_of;
use super::dataclass::{self, FieldDefault};
use super::trim::role_map;
use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;
use crate::surface::unbuilt::UnbuiltError;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.compact_checkpoint";

/// `CompactCheckpoint`: the pin's mutable slotted dataclass.
///
/// A checkpoint made in Python holds the objects its fields were given, as
/// the reference's does. One an engine holds (assigned to
/// `engine.compact_checkpoint`, or read off it) is that engine's checkpoint
/// itself ([`SharedCheckpoint`]): its fields read and write the value the
/// engine's snapshot and next request read, `file_op_facts` is a live list
/// over it, and an engine that takes another checkpoint lets go of this one,
/// which keeps what it has. A value such a checkpoint cannot hold (a field
/// of another type than its declared one) is refused with `UnbuiltError`.
#[pyclass(
    name = "CompactCheckpoint",
    module = "protocore.runtime.compact_checkpoint"
)]
pub(crate) struct PyCompactCheckpoint {
    store: Store,
}

/// The objects given to a free checkpoint, or the live list of an engine's
/// facts once read.
impl crate::gc::Trace for Store {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        match self {
            Store::Free(values) => crate::gc::Trace::trace(values, visit),
            Store::Shared { facts, .. } => crate::gc::Trace::trace(facts, visit),
        }
    }
}

crate::gc::gc_class!(PyCompactCheckpoint { traverse: [store] });

/// Where a checkpoint's fields are.
enum Store {
    /// The objects given, in field order.
    Free([Py<PyAny>; 6]),
    /// An engine's checkpoint, and the live list of its facts once read.
    Shared {
        cell: SharedCheckpoint,
        facts: Option<Py<CheckpointFacts>>,
    },
}

/// The fields, in the dataclass's order.
const FIELDS: [&str; 6] = [
    "entry_id",
    "summary",
    "retained_from_index",
    "file_op_facts",
    "instructions",
    "reason",
];

const FACTS: usize = 3;
const INDEX: usize = 2;

fn not_held(field: &str, value: &Bound<'_, PyAny>) -> PyErr {
    UnbuiltError::new_err(format!(
        "{MODULE}.CompactCheckpoint.{field} = {} on an engine's checkpoint is not built yet: \
         the native engine keeps the checkpoint as typed state",
        value
            .get_type()
            .name()
            .map(|n| n.to_string())
            .unwrap_or_default()
    ))
}

fn checked_text(field: &str, value: &Bound<'_, PyAny>) -> PyResult<String> {
    match value.cast::<PyString>() {
        Ok(text) => Ok(text.to_str()?.to_owned()),
        Err(_) => Err(not_held(field, value)),
    }
}

fn checked_index(value: &Bound<'_, PyAny>) -> PyResult<i64> {
    if value.is_instance_of::<PyBool>() || !value.is_instance_of::<PyInt>() {
        return Err(not_held("retained_from_index", value));
    }
    value
        .extract()
        .map_err(|_| not_held("retained_from_index", value))
}

fn checked_facts(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    if value.is_instance_of::<PyString>() {
        return Err(not_held("file_op_facts", value));
    }
    let iter = value
        .try_iter()
        .map_err(|_| not_held("file_op_facts", value))?;
    iter.map(|fact| {
        let fact = fact?;
        checked_text("file_op_facts", &fact)
    })
    .collect()
}

/// Write `value` into the field `slot` of `checkpoint`.
fn write_field(
    checkpoint: &mut CompactCheckpoint,
    slot: usize,
    value: &Bound<'_, PyAny>,
) -> PyResult<()> {
    match slot {
        0 => checkpoint.entry_id = checked_text(FIELDS[0], value)?,
        1 => checkpoint.summary = checked_text(FIELDS[1], value)?,
        INDEX => checkpoint.retained_from_index = checked_index(value)?,
        FACTS => checkpoint.file_op_facts = checked_facts(value)?,
        4 => checkpoint.instructions = checked_text(FIELDS[4], value)?,
        _ => checkpoint.reason = checked_text(FIELDS[5], value)?,
    }
    Ok(())
}

impl PyCompactCheckpoint {
    fn free(values: [Py<PyAny>; 6]) -> Self {
        Self {
            store: Store::Free(values),
        }
    }

    /// The object of an engine's checkpoint `cell`.
    pub(crate) fn shared(cell: SharedCheckpoint) -> Self {
        Self {
            store: Store::Shared { cell, facts: None },
        }
    }

    /// The engine checkpoint this object is, if it is one.
    pub(crate) fn cell(&self) -> Option<&SharedCheckpoint> {
        match &self.store {
            Store::Shared { cell, .. } => Some(cell),
            Store::Free(_) => None,
        }
    }

    /// Make this object an engine's checkpoint: the value it holds becomes
    /// the one value it and the engine share from now on. One that already
    /// is an engine's is shared as it is, as the pin's two engines would
    /// hold one object. Fields that are not of their declared types are
    /// read the way `to_dict` / `from_dict` would carry them.
    pub(crate) fn adopt(slf: &Bound<'_, Self>) -> PyResult<SharedCheckpoint> {
        let py = slf.py();
        if let Some(cell) = slf.borrow().cell() {
            return Ok(cell.clone());
        }
        let checkpoint = {
            let this = slf.borrow();
            let Store::Free(values) = &this.store else {
                unreachable!("a checkpoint that is no engine's holds its values");
            };
            let mut checkpoint = CompactCheckpoint::from_dict(&serde_json::Map::new());
            let strict = values
                .iter()
                .enumerate()
                .try_for_each(|(slot, value)| write_field(&mut checkpoint, slot, value.bind(py)));
            match strict {
                Ok(()) => checkpoint,
                Err(_) => {
                    let raw = crate::types::pydantic::py_to_value(&slf.call_method0("to_dict")?)?;
                    let serde_json::Value::Object(raw) = raw else {
                        return Err(pyo3::exceptions::PyTypeError::new_err(
                            "CompactCheckpoint.to_dict() did not return a mapping",
                        ));
                    };
                    CompactCheckpoint::from_dict(&raw)
                }
            }
        };
        let cell = SharedCheckpoint::new(checkpoint);
        slf.borrow_mut().store = Store::Shared {
            cell: cell.clone(),
            facts: None,
        };
        Ok(cell)
    }

    fn field(slf: &Bound<'_, Self>, slot: usize) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let mut this = slf.borrow_mut();
        match &mut this.store {
            Store::Free(values) => Ok(values[slot].clone_ref(py)),
            Store::Shared { cell, facts } => {
                if slot == FACTS {
                    if let Some(view) = facts {
                        return Ok(view.clone_ref(py).into_any());
                    }
                    let view = Py::new(py, CheckpointFacts { cell: cell.clone() })?;
                    *facts = Some(view.clone_ref(py));
                    return Ok(view.into_any());
                }
                let value = cell.get();
                Ok(match slot {
                    0 => obj(py, value.entry_id)?,
                    1 => obj(py, value.summary)?,
                    INDEX => obj(py, value.retained_from_index)?,
                    4 => obj(py, value.instructions)?,
                    _ => obj(py, value.reason)?,
                })
            }
        }
    }

    fn set_field(&mut self, slot: usize, value: Bound<'_, PyAny>) -> PyResult<()> {
        match &mut self.store {
            Store::Free(values) => {
                values[slot] = value.unbind();
                Ok(())
            }
            Store::Shared { cell, .. } => {
                let mut next = cell.get();
                write_field(&mut next, slot, &value)?;
                cell.with(|held| *held = next);
                Ok(())
            }
        }
    }

    /// The six fields as Python reads them; `file_op_facts` of an engine's
    /// checkpoint as a list.
    fn values<'py>(slf: &Bound<'py, Self>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let py = slf.py();
        if let Some(cell) = slf.borrow().cell() {
            let value = cell.get();
            return Ok(vec![
                obj(py, value.entry_id)?.into_bound(py),
                obj(py, value.summary)?.into_bound(py),
                obj(py, value.retained_from_index)?.into_bound(py),
                PyList::new(py, value.file_op_facts)?.into_any(),
                obj(py, value.instructions)?.into_bound(py),
                obj(py, value.reason)?.into_bound(py),
            ]);
        }
        (0..FIELDS.len())
            .map(|slot| Ok(Self::field(slf, slot)?.into_bound(py)))
            .collect()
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

macro_rules! checkpoint_fields {
    ($(($slot:expr, $getter:ident, $setter:ident)),* $(,)?) => {
        #[pymethods]
        impl PyCompactCheckpoint {
            $(
                #[getter]
                fn $getter(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
                    Self::field(slf, $slot)
                }

                #[setter]
                fn $setter(&mut self, value: Bound<'_, PyAny>) -> PyResult<()> {
                    self.set_field($slot, value)
                }
            )*
        }
    };
}

checkpoint_fields!(
    (0, entry_id, set_entry_id),
    (1, summary, set_summary),
    (2, retained_from_index, set_retained_from_index),
    (3, file_op_facts, set_file_op_facts),
    (4, instructions, set_instructions),
    (5, reason, set_reason),
);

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
        Ok(Self::free([
            entry_id,
            summary,
            retained_from_index,
            match file_op_facts {
                Some(v) => v,
                None => PyList::empty(py).into_any().unbind(),
            },
            match instructions {
                Some(v) => v,
                None => obj(py, "")?,
            },
            match reason {
                Some(v) => v,
                None => obj(py, DEFAULT_CHECKPOINT_REASON)?,
            },
        ]))
    }

    fn to_dict<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let py = slf.py();
        let values = Self::values(slf)?;
        let out = PyDict::new(py);
        for (slot, (name, value)) in FIELDS.iter().zip(values).enumerate() {
            if slot == FACTS {
                out.set_item(
                    *name,
                    PyList::new(py, value.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
                )?;
            } else {
                out.set_item(*name, value)?;
            }
        }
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
        let mine = PyTuple::new(py, Self::values(slf)?)?;
        let theirs = PyTuple::new(py, Self::values(other)?)?;
        obj(py, mine.eq(theirs)?)
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let values = Self::values(slf)?;
        let mut parts = Vec::with_capacity(FIELDS.len());
        for (name, value) in FIELDS.iter().zip(values) {
            parts.push(format!("{name}={}", value.repr()?));
        }
        Ok(format!("CompactCheckpoint({})", parts.join(", ")))
    }
}

/// `file_op_facts` of an engine's checkpoint: a list over the checkpoint's
/// own facts, read and written in place. Each operation is the `list`
/// operation applied to the facts as they are now and put back; a fact that
/// is not a `str` is refused with `UnbuiltError` and the facts stay as they
/// were.
#[pyclass(
    frozen,
    sequence,
    module = "protocore.runtime.compact_checkpoint",
    name = "_CheckpointFacts"
)]
pub(crate) struct CheckpointFacts {
    cell: SharedCheckpoint,
}

impl CheckpointFacts {
    fn list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, self.cell.with(|c| c.file_op_facts.clone()))
    }

    fn apply<'py, R>(
        &self,
        py: Python<'py>,
        op: impl FnOnce(&Bound<'py, PyList>) -> PyResult<R>,
    ) -> PyResult<R> {
        let list = self.list(py)?;
        let out = op(&list)?;
        let facts = checked_facts(list.as_any())?;
        self.cell.with(|c| c.file_op_facts = facts);
        Ok(out)
    }
}

#[pymethods]
impl CheckpointFacts {
    fn __len__(&self) -> usize {
        self.cell.with(|c| c.file_op_facts.len())
    }

    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.as_any().get_item(key)
    }

    fn __setitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
        value: &Bound<'py, PyAny>,
    ) -> PyResult<()> {
        self.apply(py, |list| list.as_any().set_item(key, value))
    }

    fn __delitem__<'py>(&self, py: Python<'py>, key: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, |list| list.as_any().del_item(key))
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.list(py)?.as_any().try_iter()?.into_any())
    }

    fn __contains__<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<bool> {
        self.list(py)?.contains(item)
    }

    fn __richcmp__<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, PyAny>,
        op: pyo3::pyclass::CompareOp,
    ) -> PyResult<Bound<'py, PyAny>> {
        let other = match other.cast::<CheckpointFacts>() {
            Ok(view) => view.get().list(py)?.into_any(),
            Err(_) => other.clone(),
        };
        self.list(py)?.as_any().rich_compare(other, op)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.list(py)?.repr()?.to_string())
    }

    fn __iadd__<'py>(&self, py: Python<'py>, other: &Bound<'py, PyAny>) -> PyResult<()> {
        let items: Vec<Bound<'py, PyAny>> = other.try_iter()?.collect::<PyResult<_>>()?;
        self.apply(py, |list| {
            items.iter().try_for_each(|item| list.append(item))
        })
    }

    fn append<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, |list| list.append(item))
    }

    fn extend<'py>(&self, py: Python<'py>, items: &Bound<'py, PyAny>) -> PyResult<()> {
        let items: Vec<Bound<'py, PyAny>> = items.try_iter()?.collect::<PyResult<_>>()?;
        self.apply(py, |list| {
            items.iter().try_for_each(|item| list.append(item))
        })
    }

    fn insert<'py>(&self, py: Python<'py>, index: isize, item: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, |list| {
            list.call_method1("insert", (index, item)).map(drop)
        })
    }

    fn remove<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<()> {
        self.apply(py, |list| list.call_method1("remove", (item,)).map(drop))
    }

    #[pyo3(signature = (index = -1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        self.apply(py, |list| Ok(list.call_method1("pop", (index,))?.unbind()))
    }

    fn clear(&self) {
        self.cell.with(|c| c.file_op_facts.clear());
    }

    #[pyo3(signature = (*args))]
    fn index<'py>(
        &self,
        py: Python<'py>,
        args: &Bound<'py, PyTuple>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.call_method1("index", args)
    }

    fn count<'py>(&self, py: Python<'py>, item: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        self.list(py)?.call_method1("count", (item,))
    }

    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        self.list(py)
    }

    fn reverse(&self) {
        self.cell.with(|c| c.file_op_facts.reverse());
    }

    #[pyo3(signature = (**kwargs))]
    fn sort<'py>(&self, py: Python<'py>, kwargs: Option<&Bound<'py, PyDict>>) -> PyResult<()> {
        self.apply(py, |list| list.call_method("sort", (), kwargs).map(drop))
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
    Ok(Some(PyCompactCheckpoint::free([
        obj(py, ckpt.entry_id)?,
        obj(py, ckpt.summary)?,
        obj(py, ckpt.retained_from_index)?,
        PyList::new(py, ckpt.file_op_facts)?.into_any().unbind(),
        obj(py, ckpt.instructions)?,
        obj(py, ckpt.reason)?,
    ])))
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
    py.import("collections.abc")?
        .getattr("MutableSequence")?
        .call_method1("register", (py.get_type::<CheckpointFacts>(),))?;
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
