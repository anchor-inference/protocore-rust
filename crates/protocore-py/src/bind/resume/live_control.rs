// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.live_control`: `QueuedPrompt`, `QueueSync` and
//! `QueueMerge` (the reference's dataclasses), and the functions over items,
//! queues and an engine.
//!
//! A queue entry is converted into the crate's [`QueueEntry`] (a dict, a
//! `QueuedPrompt`, or another object of which only `text` is read) and every
//! decision is the crate's ([`LiveQueues`]). A function over an engine works
//! on the native engine's own state (`EngineState::live_queues`); any other
//! object is read and written back through its attributes
//! (`_steer_queue`, `_follow_up_queue`, `_queue_sync`), as the reference
//! does. The engine's three private attributes are slots over that state
//! ([`register_slots`]): a read hands out new lists, so an in-place change of
//! a list read off the native engine (`engine._steer_queue.append(x)`) does
//! not reach the engine, an assignment does.

use protocore::contracts::runtime_constants::QueueDrainMode;
use protocore::contracts::types::{IMAGE_REFS_METADATA_KEY, QUEUED_ITEMS_METADATA_KEY};
use protocore::runtime::live_control::{
    self as live, LiveQueues, MergedEntry, QUEUED_ID_HEX_DIGITS, QUEUED_ID_PREFIX, QueueEntry,
    QueueSync, QueuedPrompt,
};
use protocore::runtime::query_engine::QueryEngine;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple};
use pythonize::{depythonize, pythonize};
use serde_json::{Map, Value};

use super::dataclass::{FieldDefault, shape};
use crate::bind::leaves::{add_function, facade_attr, slotted_frozen_error};
use crate::engine::core::QueryEngineCore;
use crate::engine::slot_attrs::{self, SlotAttr};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.live_control";
const AREA: &str = "resume";

fn json_of(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    depythonize(obj).map_err(|e| PyTypeError::new_err(e.to_string()))
}

fn py_of<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(pythonize(py, value)?)
}

/// `str(x)` of a Python object.
fn str_of(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    obj.str()?.extract()
}

// --- QueuedPrompt ---------------------------------------------------------

/// `QueuedPrompt(id, kind, text, attachments=[])`.
#[pyclass(name = "QueuedPrompt", module = "protocore.runtime.live_control")]
pub(crate) struct PyQueuedPrompt {
    #[pyo3(get, set)]
    id: Py<PyAny>,
    #[pyo3(get, set)]
    kind: Py<PyAny>,
    #[pyo3(get, set)]
    text: Py<PyAny>,
    #[pyo3(get, set)]
    attachments: Py<PyAny>,
}

crate::gc::gc_class!(PyQueuedPrompt {
    traverse: [id, kind, text, attachments]
});

impl PyQueuedPrompt {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.id.bind(py),
                self.kind.bind(py),
                self.text.bind(py),
                self.attachments.bind(py),
            ],
        )
    }

    fn native(&self, py: Python<'_>) -> PyResult<QueuedPrompt> {
        Ok(QueuedPrompt {
            id: str_of(self.id.bind(py))?,
            kind: json_of(self.kind.bind(py))?,
            text: str_of(self.text.bind(py))?,
            attachments: attachments_of(self.attachments.bind(py))?,
        })
    }

    fn of(py: Python<'_>, item: &QueuedPrompt) -> PyResult<Self> {
        Ok(Self {
            id: PyString::new(py, &item.id).into_any().unbind(),
            kind: py_of(py, &item.kind)?.unbind(),
            text: PyString::new(py, &item.text).into_any().unbind(),
            attachments: py_of(py, &Value::Array(item.attachments.clone()))?.unbind(),
        })
    }
}

/// The attachments of an item as JSON; one the core cannot read as JSON is
/// no image and stands as `null`, so it still counts as an attachment.
fn attachments_of(obj: &Bound<'_, PyAny>) -> PyResult<Vec<Value>> {
    obj.try_iter()?
        .map(|item| Ok(json_of(&item?).unwrap_or(Value::Null)))
        .collect()
}

#[pymethods]
impl PyQueuedPrompt {
    #[new]
    #[pyo3(signature = (id, kind, text, attachments = None))]
    fn new(
        py: Python<'_>,
        id: Py<PyAny>,
        kind: Py<PyAny>,
        text: Py<PyAny>,
        attachments: Option<Py<PyAny>>,
    ) -> Self {
        Self {
            id,
            kind,
            text,
            attachments: attachments.unwrap_or_else(|| PyList::empty(py).into_any().unbind()),
        }
    }

    /// `{"id", "kind", "text", "attachments": list(self.attachments)}`.
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        out.set_item("id", self.id.bind(py))?;
        out.set_item("kind", self.kind.bind(py))?;
        out.set_item("text", self.text.bind(py))?;
        out.set_item(
            "attachments",
            PyList::new(
                py,
                self.attachments
                    .bind(py)
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,
        )?;
        Ok(out)
    }

    /// `QueuedPrompt.from_dict(raw)`.
    #[classmethod]
    fn from_dict<'py>(
        cls: &Bound<'py, pyo3::types::PyType>,
        raw: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let id = raw.get_item("id")?;
        let kind = raw.get_item("kind")?;
        let text = raw.call_method1("get", ("text",))?;
        let text = if text.is_truthy()? {
            text.str()?.into_any()
        } else {
            PyString::new(py, "").into_any()
        };
        let attachments = raw.call_method1("get", ("attachments",))?;
        let attachments = if attachments.is_truthy()? {
            PyList::new(py, attachments.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
        } else {
            PyList::empty(py)
        };
        cls.call1((id.str()?, kind, text, attachments))
    }

    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let equal = slf.borrow().fields(py)?.eq(other.borrow().fields(py)?)?;
        Ok(PyBool::new(py, equal).to_owned().into_any().unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "QueuedPrompt(id={}, kind={}, text={}, attachments={})",
            self.id.bind(py).repr()?,
            self.kind.bind(py).repr()?,
            self.text.bind(py).repr()?,
            self.attachments.bind(py).repr()?
        ))
    }
}

// --- QueueSync -------------------------------------------------------------

/// `QueueSync(seen_steer=[], seen_follow_up=[], withdrawn=[], promoted=[],
/// placed=[])`.
#[pyclass(name = "QueueSync", module = "protocore.runtime.live_control")]
pub(crate) struct PyQueueSync {
    #[pyo3(get, set)]
    seen_steer: Py<PyAny>,
    #[pyo3(get, set)]
    seen_follow_up: Py<PyAny>,
    #[pyo3(get, set)]
    withdrawn: Py<PyAny>,
    #[pyo3(get, set)]
    promoted: Py<PyAny>,
    #[pyo3(get, set)]
    placed: Py<PyAny>,
}

crate::gc::gc_class!(PyQueueSync {
    traverse: [seen_steer, seen_follow_up, withdrawn, promoted, placed]
});

fn strings_of(obj: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    obj.try_iter()?.map(|item| str_of(&item?)).collect()
}

fn list_of<'py>(py: Python<'py>, items: &[String]) -> PyResult<Py<PyAny>> {
    Ok(PyList::new(py, items)?.into_any().unbind())
}

impl PyQueueSync {
    fn native(&self, py: Python<'_>) -> PyResult<QueueSync> {
        Ok(QueueSync {
            seen_steer: strings_of(self.seen_steer.bind(py))?,
            seen_follow_up: strings_of(self.seen_follow_up.bind(py))?,
            withdrawn: strings_of(self.withdrawn.bind(py))?,
            promoted: strings_of(self.promoted.bind(py))?,
            placed: strings_of(self.placed.bind(py))?,
        })
    }

    fn of(py: Python<'_>, sync: &QueueSync) -> PyResult<Self> {
        Ok(Self {
            seen_steer: list_of(py, &sync.seen_steer)?,
            seen_follow_up: list_of(py, &sync.seen_follow_up)?,
            withdrawn: list_of(py, &sync.withdrawn)?,
            promoted: list_of(py, &sync.promoted)?,
            placed: list_of(py, &sync.placed)?,
        })
    }

    /// Write `sync` back into this object, list by list.
    fn store(&mut self, py: Python<'_>, sync: &QueueSync) -> PyResult<()> {
        *self = Self::of(py, sync)?;
        Ok(())
    }

    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.seen_steer.bind(py),
                self.seen_follow_up.bind(py),
                self.withdrawn.bind(py),
                self.promoted.bind(py),
                self.placed.bind(py),
            ],
        )
    }
}

#[pymethods]
impl PyQueueSync {
    #[new]
    #[pyo3(signature = (seen_steer = None, seen_follow_up = None, withdrawn = None, promoted = None, placed = None))]
    fn new(
        py: Python<'_>,
        seen_steer: Option<Py<PyAny>>,
        seen_follow_up: Option<Py<PyAny>>,
        withdrawn: Option<Py<PyAny>>,
        promoted: Option<Py<PyAny>>,
        placed: Option<Py<PyAny>>,
    ) -> Self {
        let empty = || PyList::empty(py).into_any().unbind();
        Self {
            seen_steer: seen_steer.unwrap_or_else(empty),
            seen_follow_up: seen_follow_up.unwrap_or_else(empty),
            withdrawn: withdrawn.unwrap_or_else(empty),
            promoted: promoted.unwrap_or_else(empty),
            placed: placed.unwrap_or_else(empty),
        }
    }

    /// `[*self.seen_steer, *self.seen_follow_up]`.
    fn seen<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        for list in [&self.seen_steer, &self.seen_follow_up] {
            for item in list.bind(py).try_iter()? {
                out.append(item?)?;
            }
        }
        Ok(out)
    }

    fn __eq__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let equal = slf.borrow().fields(py)?.eq(other.borrow().fields(py)?)?;
        Ok(PyBool::new(py, equal).to_owned().into_any().unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "QueueSync(seen_steer={}, seen_follow_up={}, withdrawn={}, promoted={}, placed={})",
            self.seen_steer.bind(py).repr()?,
            self.seen_follow_up.bind(py).repr()?,
            self.withdrawn.bind(py).repr()?,
            self.promoted.bind(py).repr()?,
            self.placed.bind(py).repr()?
        ))
    }
}

// --- QueueMerge ------------------------------------------------------------

const MERGE_FIELDS: &[&str] = &["steer", "follow_up", "consumed"];

/// `QueueMerge(steer, follow_up, consumed)` (frozen).
#[pyclass(name = "QueueMerge", module = "protocore.runtime.live_control", frozen)]
pub(crate) struct PyQueueMerge {
    steer: Py<PyAny>,
    follow_up: Py<PyAny>,
    consumed: Py<PyAny>,
}

crate::gc::gc_class!(PyQueueMerge {
    traverse: [steer, follow_up, consumed]
});

impl PyQueueMerge {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                self.steer.bind(py),
                self.follow_up.bind(py),
                self.consumed.bind(py),
            ],
        )
    }
}

#[pymethods]
impl PyQueueMerge {
    #[new]
    fn new(steer: Py<PyAny>, follow_up: Py<PyAny>, consumed: Py<PyAny>) -> Self {
        Self {
            steer,
            follow_up,
            consumed,
        }
    }

    #[getter]
    fn steer(&self, py: Python<'_>) -> Py<PyAny> {
        self.steer.clone_ref(py)
    }

    #[getter]
    fn follow_up(&self, py: Python<'_>) -> Py<PyAny> {
        self.follow_up.clone_ref(py)
    }

    #[getter]
    fn consumed(&self, py: Python<'_>) -> Py<PyAny> {
        self.consumed.clone_ref(py)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "QueueMerge",
            name,
            MERGE_FIELDS,
            false,
        ))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(slotted_frozen_error(
            py,
            "QueueMerge",
            name,
            MERGE_FIELDS,
            true,
        ))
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
            "QueueMerge(steer={}, follow_up={}, consumed={})",
            self.steer.bind(py).repr()?,
            self.follow_up.bind(py).repr()?,
            self.consumed.bind(py).repr()?
        ))
    }
}

// --- entries ---------------------------------------------------------------

/// One queue entry as the crate reads it.
pub(crate) fn entry_of(obj: &Bound<'_, PyAny>) -> PyResult<QueueEntry> {
    let py = obj.py();
    if let Ok(item) = obj.cast::<PyQueuedPrompt>() {
        return Ok(QueueEntry::Prompt(item.borrow().native(py)?));
    }
    if obj.is_instance_of::<PyDict>() {
        return match json_of(obj)? {
            Value::Object(map) => Ok(QueueEntry::Dict(map)),
            _ => Err(PyTypeError::new_err(
                "a queue dict that is not a JSON object",
            )),
        };
    }
    // `str(getattr(raw, "text", "") or "")`.
    let text = match obj.getattr("text") {
        Ok(text) if text.is_truthy()? => str_of(&text)?,
        Ok(_) => String::new(),
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => String::new(),
        Err(e) => return Err(e),
    };
    Ok(QueueEntry::Other { text })
}

fn entries_of(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<QueueEntry>> {
    match obj {
        Some(obj) if obj.is_truthy()? => obj.try_iter()?.map(|item| entry_of(&item?)).collect(),
        _ => Ok(Vec::new()),
    }
}

/// One entry as a Python object; the engine keeps only dicts and items.
pub(crate) fn entry_to_py<'py>(py: Python<'py>, entry: &QueueEntry) -> PyResult<Bound<'py, PyAny>> {
    match entry {
        QueueEntry::Dict(map) => py_of(py, &Value::Object(map.clone())),
        QueueEntry::Prompt(item) => Ok(Bound::new(py, PyQueuedPrompt::of(py, item)?)?.into_any()),
        QueueEntry::Other { .. } => Err(PyTypeError::new_err(
            "the native engine's queues hold dicts and QueuedPrompt items only",
        )),
    }
}

fn entries_to_py<'py>(py: Python<'py>, entries: &[QueueEntry]) -> PyResult<Bound<'py, PyList>> {
    PyList::new(
        py,
        entries
            .iter()
            .map(|entry| entry_to_py(py, entry))
            .collect::<PyResult<Vec<_>>>()?,
    )
}

fn item_to_py<'py>(py: Python<'py>, item: &QueuedPrompt) -> PyResult<Bound<'py, PyAny>> {
    Ok(Bound::new(py, PyQueuedPrompt::of(py, item)?)?.into_any())
}

fn items_to_py<'py>(py: Python<'py>, items: &[QueuedPrompt]) -> PyResult<Bound<'py, PyList>> {
    PyList::new(
        py,
        items
            .iter()
            .map(|item| item_to_py(py, item))
            .collect::<PyResult<Vec<_>>>()?,
    )
}

// --- the engine's state ----------------------------------------------------

/// The live queues of `engine`: the native engine's own state, or another
/// object's attributes, read, changed by `f`, and written back.
fn with_queues<R>(engine: &Bound<'_, PyAny>, f: impl FnOnce(&mut LiveQueues) -> R) -> PyResult<R> {
    with_queues_assigning(engine, |_| false, f)
}

/// [`with_queues`] for a function of the reference that assigns the
/// queues afresh (`engine._steer_queue = [...]`): on the native engine a
/// queue `f` changed - both, when `both` says so of `f`'s answer - is a new
/// list, so a host that holds the old one keeps it
/// (`QueryEngine::replace_live_queues`).
fn with_queues_assigning<R>(
    engine: &Bound<'_, PyAny>,
    both: impl FnOnce(&R) -> bool,
    f: impl FnOnce(&mut LiveQueues) -> R,
) -> PyResult<R> {
    if let Ok(core) = engine.cast::<QueryEngineCore>() {
        return Ok(core
            .get()
            .engine("_steer_queue")?
            .replace_live_queues(both, f));
    }
    let py = engine.py();
    let steer = engine.getattr("_steer_queue").ok();
    let follow_up = engine.getattr("_follow_up_queue").ok();
    let sync_obj = _queue_sync(py, engine)?;
    let mut queues = LiveQueues {
        steer: entries_of(steer.as_ref())?,
        follow_up: entries_of(follow_up.as_ref())?,
        sync: sync_obj.borrow(py).native(py)?,
    };
    let before = queues.clone();
    let out = f(&mut queues);
    if queues.steer != before.steer {
        engine.setattr("_steer_queue", entries_to_py(py, &queues.steer)?)?;
    }
    if queues.follow_up != before.follow_up {
        engine.setattr("_follow_up_queue", entries_to_py(py, &queues.follow_up)?)?;
    }
    if queues.sync != before.sync {
        sync_obj.borrow_mut(py).store(py, &queues.sync)?;
    }
    Ok(out)
}

/// `_queue_sync(engine)`: the engine's `QueueSync`, made and set when it
/// has none.
#[pyfunction]
fn _queue_sync(py: Python<'_>, engine: &Bound<'_, PyAny>) -> PyResult<Py<PyQueueSync>> {
    if let Ok(found) = engine.getattr("_queue_sync")
        && let Ok(sync) = found.cast_into::<PyQueueSync>()
    {
        return Ok(sync.unbind());
    }
    let made = Py::new(py, PyQueueSync::of(py, &QueueSync::default())?)?;
    engine.setattr("_queue_sync", made.bind(py))?;
    Ok(made)
}

// --- functions -------------------------------------------------------------

/// `new_queued_prompt(kind, text, *, attachments=None, item_id=None)`.
#[pyfunction]
#[pyo3(signature = (kind, text, *, attachments = None, item_id = None))]
fn new_queued_prompt<'py>(
    py: Python<'py>,
    kind: Py<PyAny>,
    text: Py<PyAny>,
    attachments: Option<&Bound<'py, PyAny>>,
    item_id: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyQueuedPrompt>> {
    let id = match item_id {
        Some(id) if id.is_truthy()? => id.clone().unbind(),
        _ => {
            let hex: String = facade_attr(py, MODULE, "uuid4")?
                .call0()?
                .getattr("hex")?
                .extract()?;
            let short: String = hex.chars().take(QUEUED_ID_HEX_DIGITS).collect();
            PyString::new(py, &format!("{QUEUED_ID_PREFIX}{short}"))
                .into_any()
                .unbind()
        }
    };
    let attachments = match attachments {
        Some(a) if a.is_truthy()? => PyList::new(py, a.try_iter()?.collect::<PyResult<Vec<_>>>()?)?,
        _ => PyList::empty(py),
    };
    Bound::new(
        py,
        PyQueuedPrompt {
            id,
            kind,
            text,
            attachments: attachments.into_any().unbind(),
        },
    )
}

/// `enqueue(queue, item, rc)`: `[*queue, item]` under the caps.
#[pyfunction]
fn enqueue<'py>(
    py: Python<'py>,
    queue: &Bound<'py, PyAny>,
    item: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let rc = snapshot_of(rc)?;
    let text = str_of(&item.getattr("text")?)?;
    let held: Vec<Bound<'py, PyAny>> = queue.try_iter()?.collect::<PyResult<_>>()?;
    if let Some(reason) = live::enqueue_refusal(held.len(), &text, &rc) {
        return Err(PyValueError::new_err(reason));
    }
    let out = PyList::new(py, held)?;
    out.append(item)?;
    Ok(out)
}

/// `place_items(queue, mode)`: `(placed, remaining)`.
#[pyfunction]
fn place_items<'py>(
    py: Python<'py>,
    queue: &Bound<'py, PyAny>,
    mode: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let held: Vec<Bound<'py, PyAny>> = queue.try_iter()?.collect::<PyResult<_>>()?;
    let mode = if mode.eq("all")? {
        QueueDrainMode::All
    } else {
        QueueDrainMode::OneAtATime
    };
    let placed = live::placed_count(held.len(), mode);
    PyTuple::new(
        py,
        [
            PyList::new(py, &held[..placed])?,
            PyList::new(py, &held[placed..])?,
        ],
    )
}

/// `_image_ref(attachment)`.
#[pyfunction]
fn _image_ref<'py>(
    py: Python<'py>,
    attachment: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let blob_ref = attachment.call_method1("get", ("blob_ref",))?;
    let mime_type = attachment.call_method1("get", ("mime_type",))?;
    let mut probe = Map::new();
    if let Ok(b) = blob_ref.cast::<PyString>() {
        probe.insert("blob_ref".into(), Value::from(b.to_str()?));
    }
    if let Ok(m) = mime_type.cast::<PyString>() {
        probe.insert("mime_type".into(), Value::from(m.to_str()?));
    }
    let Some(image) = live::image_ref(&probe) else {
        return Ok(None);
    };
    let kwargs = PyDict::new(py);
    kwargs.set_item("blob_ref", image.blob_ref)?;
    kwargs.set_item("mime_type", image.mime_type)?;
    Ok(Some(
        facade_attr(py, "protocore.contracts.types", "ImageRefBlock")?.call((), Some(&kwargs))?,
    ))
}

/// One placed item as the placement reads it (`text`, `attachments`), and
/// the record the message keeps of it (`id`, `kind`, `list(attachments)`).
fn placed_item(item: &Bound<'_, PyAny>) -> PyResult<QueuedPrompt> {
    Ok(QueuedPrompt {
        id: String::new(),
        kind: Value::Null,
        text: str_of(&item.getattr("text")?)?,
        attachments: item
            .getattr("attachments")?
            .try_iter()?
            .map(|a| {
                let a = a?;
                // Only a dict can be an image (`isinstance(attachment, dict)`).
                Ok(if a.is_instance_of::<PyDict>() {
                    json_of(&a).unwrap_or(Value::Null)
                } else {
                    Value::Null
                })
            })
            .collect::<PyResult<_>>()?,
    })
}

/// `placed_as_user_message(items)`.
#[pyfunction]
fn placed_as_user_message<'py>(
    py: Python<'py>,
    items: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let held: Vec<Bound<'py, PyAny>> = items.try_iter()?.collect::<PyResult<_>>()?;
    let read = held.iter().map(placed_item).collect::<PyResult<Vec<_>>>()?;
    let Some(placement) = live::placement(&read) else {
        return Ok(None);
    };
    let metadata = PyDict::new(py);
    let records = PyList::empty(py);
    for item in &held {
        let record = PyDict::new(py);
        record.set_item("id", item.getattr("id")?)?;
        record.set_item("kind", item.getattr("kind")?)?;
        record.set_item(
            "attachments",
            PyList::new(
                py,
                item.getattr("attachments")?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?,
        )?;
        records.append(record)?;
    }
    metadata.set_item(QUEUED_ITEMS_METADATA_KEY, records)?;
    if !placement.images.is_empty() {
        let dumped = placement
            .images
            .iter()
            .map(|image| {
                serde_json::to_value(image).map_err(|e| PyValueError::new_err(e.to_string()))
            })
            .collect::<PyResult<Vec<_>>>()?;
        metadata.set_item(IMAGE_REFS_METADATA_KEY, py_of(py, &Value::Array(dumped))?)?;
    }
    let types = "protocore.contracts.types";
    let blocks = PyList::empty(py);
    if let Some(text) = placement.text {
        let kwargs = PyDict::new(py);
        kwargs.set_item("text", text)?;
        blocks.append(facade_attr(py, types, "TextBlock")?.call((), Some(&kwargs))?)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "role",
        facade_attr(py, types, "MessageRole")?.getattr("user")?,
    )?;
    kwargs.set_item("content_blocks", blocks)?;
    kwargs.set_item("metadata", metadata)?;
    Ok(Some(
        facade_attr(py, types, "Message")?.call((), Some(&kwargs))?,
    ))
}

/// `validate_thinking_for_mode(run_mode, thinking_enabled)`.
#[pyfunction]
fn validate_thinking_for_mode(
    run_mode: &Bound<'_, PyAny>,
    thinking_enabled: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let mode = run_mode.extract::<String>().unwrap_or_default();
    let mode = if run_mode.eq(&mode)? {
        mode
    } else {
        String::new()
    };
    match live::thinking_refusal(&mode, thinking_enabled.is_truthy()?) {
        Some(reason) => Err(PyValueError::new_err(reason)),
        None => Ok(()),
    }
}

#[pyfunction]
fn lease_key(
    scope_id: &Bound<'_, PyAny>,
    session_id: &Bound<'_, PyAny>,
    lane: &Bound<'_, PyAny>,
) -> PyResult<String> {
    Ok(live::lease_key(
        &str_of(scope_id)?,
        &str_of(session_id)?,
        &str_of(lane)?,
    ))
}

/// `_restorable(raw, kind)`.
#[pyfunction]
fn _restorable<'py>(
    py: Python<'py>,
    raw: &Bound<'py, PyAny>,
    kind: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    if let Ok(item) = raw.cast::<PyQueuedPrompt>() {
        // The item itself, when it carries anything.
        let native = item.borrow().native(py)?;
        return Ok(QueueEntry::Prompt(native)
            .restorable(kind)
            .map(|_| raw.clone()));
    }
    entry_of(raw)?
        .restorable(kind)
        .map(|item| item_to_py(py, &item))
        .transpose()
}

#[pyfunction]
fn restore_queued_items<'py>(
    py: Python<'py>,
    engine: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    // `engine._steer_queue = []; engine._follow_up_queue = []`.
    let items = with_queues_assigning(engine, |_| true, LiveQueues::restore)?;
    if engine.cast::<QueryEngineCore>().is_err() {
        // `engine._steer_queue = []` even when nothing was queued.
        engine.setattr("_steer_queue", PyList::empty(py))?;
        engine.setattr("_follow_up_queue", PyList::empty(py))?;
    }
    items_to_py(py, &items)
}

#[pyfunction]
fn restore_queued_prompts(engine: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    // `engine._steer_queue = []; engine._follow_up_queue = []`.
    let items = with_queues_assigning(engine, |_| true, LiveQueues::restore)?;
    if engine.cast::<QueryEngineCore>().is_err() {
        let py = engine.py();
        engine.setattr("_steer_queue", PyList::empty(py))?;
        engine.setattr("_follow_up_queue", PyList::empty(py))?;
    }
    Ok(items
        .iter()
        .map(|item| item.stripped().to_string())
        .filter(|text| !text.is_empty())
        .collect())
}

#[pyfunction]
fn _queue_item_id(raw: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(item) = raw.cast::<PyQueuedPrompt>() {
        return str_of(item.borrow().id.bind(raw.py()));
    }
    if !raw.is_instance_of::<PyDict>() {
        return Ok(String::new());
    }
    Ok(entry_of(raw)?.item_id())
}

/// `merge_queue(kept, stored, seen)`: the kept entries, then the stored
/// ones the engine neither holds nor was handed, as the objects given.
#[pyfunction]
fn merge_queue<'py>(
    py: Python<'py>,
    kept: &Bound<'py, PyAny>,
    stored: &Bound<'py, PyAny>,
    seen: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let kept: Vec<Bound<'py, PyAny>> = kept.try_iter()?.collect::<PyResult<_>>()?;
    let stored: Vec<Bound<'py, PyAny>> = stored.try_iter()?.collect::<PyResult<_>>()?;
    let kept_ids = kept
        .iter()
        .map(_queue_item_id)
        .collect::<PyResult<Vec<_>>>()?;
    let stored_ids = stored
        .iter()
        .map(_queue_item_id)
        .collect::<PyResult<Vec<_>>>()?;
    let mask = live::merge_queue_mask(&kept_ids, &stored_ids, &strings_of(seen)?);
    let out = PyList::new(py, &kept)?;
    for (item, keep) in stored.iter().zip(mask) {
        if keep {
            out.append(item)?;
        }
    }
    Ok(out)
}

#[pyfunction]
fn queued_items<'py>(py: Python<'py>, engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let items = with_queues(engine, |q| q.queued_items())?;
    items_to_py(py, &items)
}

#[pyfunction]
#[pyo3(signature = (engine, kind, text, *, attachments = None, item_id = None))]
fn queue_input<'py>(
    py: Python<'py>,
    engine: &Bound<'py, PyAny>,
    kind: Py<PyAny>,
    text: Py<PyAny>,
    attachments: Option<&Bound<'py, PyAny>>,
    item_id: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyQueuedPrompt>> {
    let item = new_queued_prompt(py, kind, text, attachments, item_id)?;
    let native = item.borrow().native(py)?;
    let rc = snapshot_of(&engine.getattr("config")?.getattr("rc")?)?;
    with_queues(engine, |q| q.queue_input(&native, &rc))?
        .map_err(|refusal| PyValueError::new_err(refusal.0))?;
    Ok(item)
}

#[pyfunction]
fn withdraw_queued(engine: &Bound<'_, PyAny>, item_id: &str) -> PyResult<bool> {
    // `engine._steer_queue = kept_steer; engine._follow_up_queue = ...`.
    with_queues_assigning(engine, |_| true, |q| q.withdraw(item_id))
}

#[pyfunction]
fn promote_queued(engine: &Bound<'_, PyAny>, item_id: &str) -> PyResult<bool> {
    // Both assigned when the follow-up moved.
    with_queues_assigning(engine, |moved| *moved, |q| q.promote(item_id))
}

#[pyfunction]
fn load_queued(
    engine: &Bound<'_, PyAny>,
    steer: &Bound<'_, PyAny>,
    follow_up: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let steer = entries_of(Some(steer))?;
    let follow_up = entries_of(Some(follow_up))?;
    with_queues_assigning(engine, |_| true, |q| q.load(&steer, &follow_up))
}

#[pyfunction]
fn merge_queued<'py>(
    py: Python<'py>,
    engine: &Bound<'py, PyAny>,
    stored_steer: &Bound<'py, PyAny>,
    stored_follow_up: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyQueueMerge>> {
    let steer: Vec<Bound<'py, PyAny>> = stored_steer.try_iter()?.collect::<PyResult<_>>()?;
    let follow: Vec<Bound<'py, PyAny>> = stored_follow_up.try_iter()?.collect::<PyResult<_>>()?;
    let steer_ids = steer
        .iter()
        .map(_queue_item_id)
        .collect::<PyResult<Vec<_>>>()?;
    let follow_ids = follow
        .iter()
        .map(_queue_item_id)
        .collect::<PyResult<Vec<_>>>()?;
    let merge = with_queues(engine, |q| q.merge(&steer_ids, &follow_ids))?;
    let build = |entries: &[MergedEntry],
                 stored: &[Bound<'py, PyAny>]|
     -> PyResult<Bound<'py, PyList>> {
        let out = PyList::empty(py);
        for entry in entries {
            match entry {
                MergedEntry::Kept(map) => out.append(py_of(py, &Value::Object(map.clone()))?)?,
                MergedEntry::Stored(index) => out.append(&stored[*index])?,
            }
        }
        Ok(out)
    };
    Bound::new(
        py,
        PyQueueMerge {
            steer: build(&merge.steer, &steer)?.into_any().unbind(),
            follow_up: build(&merge.follow_up, &follow)?.into_any().unbind(),
            consumed: PyList::new(py, &merge.consumed)?.into_any().unbind(),
        },
    )
}

/// `note_placed(engine, item_ids)`.
#[pyfunction]
fn note_placed(engine: &Bound<'_, PyAny>, item_ids: &Bound<'_, PyAny>) -> PyResult<()> {
    let ids = item_ids
        .try_iter()?
        .map(|id| str_of(&id?))
        .collect::<PyResult<Vec<_>>>()?;
    with_queues(engine, |q| q.note_placed(ids.iter().map(String::as_str)))
}

#[pyfunction]
fn leftover_queued_ids(engine: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    with_queues(engine, |q| q.leftover_ids())
}

// --- the engine's slots ----------------------------------------------------

fn get_sync(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let sync = engine.with_state_host(|s| s.live_queues.sync.clone());
    Ok(Py::new(py, PyQueueSync::of(py, &sync)?)?.into_any())
}

fn set_sync(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = value.py();
    let sync = match value.cast::<PyQueueSync>() {
        Ok(sync) => sync.borrow().native(py)?,
        Err(_) => {
            return Err(PyTypeError::new_err(
                "engine._queue_sync of the native engine is a QueueSync",
            ));
        }
    };
    engine.with_state_host(|s| s.live_queues.sync = sync);
    Ok(())
}

fn register_slots(py: Python<'_>) -> PyResult<()> {
    // `_steer_queue` and `_follow_up_queue` are live lists of the engine
    // object (`engine::state_list`), over `entry_of` / `entry_to_py`.
    slot_attrs::register(
        py,
        SlotAttr {
            name: "_queue_sync",
            area: AREA,
            get: get_sync,
            set: set_sync,
            del: None,
        },
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    let prompt = py.get_type::<PyQueuedPrompt>();
    shape(
        py,
        &prompt,
        &[
            ("id", "str", FieldDefault::Required),
            ("kind", "QueueKind", FieldDefault::Required),
            ("text", "str", FieldDefault::Required),
            ("attachments", "list[dict[str, Any]]", FieldDefault::List),
        ],
        false,
    )?;
    ns.add("QueuedPrompt", prompt)?;
    let sync = py.get_type::<PyQueueSync>();
    shape(
        py,
        &sync,
        &[
            ("seen_steer", "list[str]", FieldDefault::List),
            ("seen_follow_up", "list[str]", FieldDefault::List),
            ("withdrawn", "list[str]", FieldDefault::List),
            ("promoted", "list[str]", FieldDefault::List),
            ("placed", "list[str]", FieldDefault::List),
        ],
        false,
    )?;
    ns.add("QueueSync", sync)?;
    let merge = py.get_type::<PyQueueMerge>();
    shape(
        py,
        &merge,
        &[
            ("steer", "list[dict[str, Any]]", FieldDefault::Required),
            ("follow_up", "list[dict[str, Any]]", FieldDefault::Required),
            ("consumed", "list[str]", FieldDefault::Required),
        ],
        true,
    )?;
    ns.add("QueueMerge", merge)?;
    for function in [
        wrap_pyfunction!(new_queued_prompt, &ns)?,
        wrap_pyfunction!(enqueue, &ns)?,
        wrap_pyfunction!(place_items, &ns)?,
        wrap_pyfunction!(_image_ref, &ns)?,
        wrap_pyfunction!(placed_as_user_message, &ns)?,
        wrap_pyfunction!(validate_thinking_for_mode, &ns)?,
        wrap_pyfunction!(lease_key, &ns)?,
        wrap_pyfunction!(_restorable, &ns)?,
        wrap_pyfunction!(restore_queued_items, &ns)?,
        wrap_pyfunction!(restore_queued_prompts, &ns)?,
        wrap_pyfunction!(_queue_item_id, &ns)?,
        wrap_pyfunction!(merge_queue, &ns)?,
        wrap_pyfunction!(_queue_sync, &ns)?,
        wrap_pyfunction!(queued_items, &ns)?,
        wrap_pyfunction!(queue_input, &ns)?,
        wrap_pyfunction!(withdraw_queued, &ns)?,
        wrap_pyfunction!(promote_queued, &ns)?,
        wrap_pyfunction!(load_queued, &ns)?,
        wrap_pyfunction!(merge_queued, &ns)?,
        wrap_pyfunction!(note_placed, &ns)?,
        wrap_pyfunction!(leftover_queued_ids, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    register_slots(py)?;
    Ok(())
}
