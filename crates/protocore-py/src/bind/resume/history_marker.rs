// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the session store holds, as the engine knows it
//! (`query_engine.py:4647-4715`): the persisted-history marker, its epoch and
//! the session-state notice, a `#[pymethods]` block of its own on the engine.
//!
//! The marker is the crate's (`EngineState::persisted_history`, weak
//! pointers to the messages handed over, kept across a re-arm): whether
//! there is one is the crate's to say (`forget_persisted_history`, a resume,
//! the host writing `_persisted_history = None`).
//!
//! **What it names is the host's objects.** `note_history_persisted` also
//! keeps the reference's own value, `tuple(weakref.ref(m) for m in
//! history)`, among the engine's objects, and `persisted_history_marker`
//! reads as that tuple while the crate holds a marker (only this note sets
//! one; a copy of the engine shares both). A message is then the object it was, as on the pin, whatever
//! happened to it in place: a store that stamps a message's metadata after
//! the hand-over (`message.metadata.setdefault(...)`) makes the history put
//! a new allocation in its place (`engine/history.rs`, the look), and an
//! assignment of the same objects builds another one, so a comparison over
//! the history's allocations would call every later round a rewrite; and
//! two objects over one allocation (`model_copy()` of an unchanged message)
//! are still two. Without that tuple (an engine object that did not note
//! the marker it holds) the marker reads from the crate's: a message the
//! history no longer holds reads as a dead reference, which is what the
//! comparison concludes anyway (a rewrite), and a message that was not in
//! the history when it was noted matches nothing.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use protocore::contracts::types::Message;
use protocore::runtime::history_persist::PersistMarker;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::live::SessionStateNotice;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use crate::engine::core::QueryEngineCore;
use crate::engine::history::EngineHistory;

/// The key of the engine's objects under which the marker noted last is
/// kept as the reference's tuple of weak references (see the module's notes).
const NOTED: &str = "\0persisted_history";

/// The engine's history and the Python object of each of its messages, in
/// order.
fn history_objects<'py>(
    slf: &Bound<'py, QueryEngineCore>,
    engine: &QueryEngine,
) -> PyResult<(Vec<Arc<Message>>, Bound<'py, PyList>)> {
    let py = slf.py();
    let history = slf.as_any().getattr("history")?;
    let history = history.cast::<EngineHistory>()?.borrow();
    loop {
        let snapshot = engine.history();
        let objects = history.to_list(py)?;
        let messages: Vec<Arc<Message>> = (0..snapshot.len())
            .filter_map(|i| snapshot.get_shared(i).cloned())
            .collect();
        // A turn on another thread may have moved the history between the two
        // reads; they are taken again until they agree.
        if messages.len() == objects.len() && engine.history().len() == messages.len() {
            return Ok((messages, objects));
        }
    }
}

/// `weakref.ref(x)` of an object that is already gone.
fn dead_ref(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let weakref = py.import("weakref")?.getattr("ref")?;
    weakref.call1((pyo3::types::PySet::empty(py)?,))
}

/// The marker as the reference's tuple of weak references.
fn marker_to_host(slf: &Bound<'_, QueryEngineCore>) -> PyResult<Py<PyAny>> {
    let py = slf.py();
    let engine = slf.get().engine("persisted_history_marker")?;
    let Some(marker) = engine.with_state_host(|s| s.persisted_history.clone()) else {
        return Ok(py.None());
    };
    let (messages, objects) = history_objects(slf, engine)?;
    let position: HashMap<*const Message, usize> = messages
        .iter()
        .enumerate()
        .map(|(i, m)| (Arc::as_ptr(m), i))
        .collect();
    let weakref = py.import("weakref")?.getattr("ref")?;
    let mut refs = Vec::with_capacity(marker.len());
    for weak in marker.iter() {
        let live = weak
            .upgrade()
            .and_then(|m| position.get(&Arc::as_ptr(&m)).copied());
        refs.push(match live {
            Some(index) => weakref.call1((objects.get_item(index)?,))?,
            None => dead_ref(py)?,
        });
    }
    Ok(PyTuple::new(py, refs)?.into_any().unbind())
}

/// The marker of `messages` (Python message objects): each one's message in
/// the engine's history, by identity.
fn marker_of_host(
    slf: &Bound<'_, QueryEngineCore>,
    engine: &QueryEngine,
    messages: &[Bound<'_, PyAny>],
) -> PyResult<PersistMarker> {
    let (shared, objects) = history_objects(slf, engine)?;
    let position: HashMap<usize, usize> = objects
        .iter()
        .enumerate()
        .map(|(i, obj)| (obj.as_ptr() as usize, i))
        .collect();
    Ok(messages
        .iter()
        .map(|obj| match position.get(&(obj.as_ptr() as usize)) {
            Some(&index) => Arc::downgrade(&shared[index]),
            None => Weak::new(),
        })
        .collect())
}

#[pymethods]
impl QueryEngineCore {
    /// `persisted_history_marker` (`:4651`): weak references to the messages
    /// the store has been handed, in order; `None` when its copy is unknown.
    #[getter]
    fn persisted_history_marker(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let engine = slf.get().engine("persisted_history_marker")?;
        let Some(len) = engine.with_state_host(|s| s.persisted_history.as_ref().map(|m| m.len()))
        else {
            return Ok(py.None());
        };
        if let Some(noted) = slf.get().objects.bind(py).get_item(NOTED)?
            && let Ok(noted) = noted.cast_into::<PyTuple>()
            && noted.len() == len
        {
            return Ok(noted.into_any().unbind());
        }
        marker_to_host(slf)
    }

    /// `persisted_history_epoch` (`:4671`): bumped whenever the marker is
    /// invalidated.
    #[getter]
    fn persisted_history_epoch(&self) -> PyResult<i64> {
        Ok(self
            .engine("persisted_history_epoch")?
            .with_state_host(|s| s.persisted_history_epoch))
    }

    /// `note_history_persisted(history)` (`:4675`).
    fn note_history_persisted(slf: &Bound<'_, Self>, history: Bound<'_, PyAny>) -> PyResult<()> {
        let engine = slf.get().engine("note_history_persisted")?;
        let py = slf.py();
        let messages = history.try_iter()?.collect::<PyResult<Vec<_>>>()?;
        let weakref = py.import("weakref")?.getattr("ref")?;
        let refs = messages
            .iter()
            .map(|message| weakref.call1((message,)))
            .collect::<PyResult<Vec<_>>>()?;
        let noted = PyTuple::new(py, refs)?;
        let marker = marker_of_host(slf, engine, &messages)?;
        slf.get().objects.bind(py).set_item(NOTED, noted)?;
        engine.with_state_host(|s| s.persisted_history = Some(marker));
        Ok(())
    }

    /// `forget_persisted_history()` (`:4684`).
    fn forget_persisted_history(&self) -> PyResult<()> {
        self.engine("forget_persisted_history")?
            .forget_persisted_history();
        Ok(())
    }

    /// `session_state_changed` (`:4700`).
    #[getter]
    fn session_state_changed(&self) -> PyResult<bool> {
        Ok(self
            .engine("session_state_changed")?
            .slots()
            .with_unwitnessed(|n: &mut SessionStateNotice| n.dirty))
    }

    /// `note_session_state_changed()` (`:4704`).
    fn note_session_state_changed(&self) -> PyResult<()> {
        self.engine("note_session_state_changed")?
            .slots()
            .with_unwitnessed(|n: &mut SessionStateNotice| n.dirty = true);
        Ok(())
    }

    /// `note_session_state_persisted()` (`:4713`).
    fn note_session_state_persisted(&self) -> PyResult<()> {
        self.engine("note_session_state_persisted")?
            .slots()
            .with_unwitnessed(|n: &mut SessionStateNotice| n.dirty = false);
        Ok(())
    }
}

/// `engine._session_state_dirty`.
fn get_dirty(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .slots()
        .with_unwitnessed(|n: &mut SessionStateNotice| n.dirty)
        .into_py_any(py)
}

fn set_dirty(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: bool = value.extract()?;
    engine
        .slots()
        .with_unwitnessed(|n: &mut SessionStateNotice| n.dirty = value);
    Ok(())
}

/// `engine._persisted_history_epoch`.
fn get_epoch(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    use pyo3::IntoPyObjectExt;
    engine
        .with_state_host(|s| s.persisted_history_epoch)
        .into_py_any(py)
}

fn set_epoch(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count("_persisted_history_epoch", value)?;
    engine.with_state_host(|s| s.persisted_history_epoch = value);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    use crate::engine::slot_attrs::{SlotAttr, SlotGet, SlotSet, register};
    for (name, get, set) in [
        (
            "_session_state_dirty",
            get_dirty as SlotGet,
            set_dirty as SlotSet,
        ),
        ("_persisted_history_epoch", get_epoch, set_epoch),
    ] {
        register(
            m.py(),
            SlotAttr {
                name,
                area: "resume",
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
