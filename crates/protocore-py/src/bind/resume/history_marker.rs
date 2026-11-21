// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the session store holds, as the engine knows it
//! (`query_engine.py:4647-4715`): the persisted-history marker, its epoch and
//! the session-state notice, a `#[pymethods]` block of its own on the engine.
//!
//! The marker is the reference's own value, `tuple(weakref.ref(m) for m in
//! history)`, kept among the engine's objects by `note_history_persisted`
//! (a copy of the engine shares them). Whether there is one is the crate's
//! to say (`EngineState::persisted_history`, kept across a re-arm, cleared by
//! `forget_persisted_history`, a resume and the host writing
//! `_persisted_history = None`): the crate holds a marker of the noted
//! length and `persisted_history_marker` reads as the noted tuple while it
//! does, `None` when it does not.
//!
//! A message is the object it was, as on the pin, whatever happened to it in
//! place. A store that stamps a message's metadata after the hand-over
//! (`message.metadata.setdefault(...)`) makes the history put a new
//! allocation in its place (`engine/history.rs`, the look), and an
//! assignment of the same objects builds another one, so a marker over the
//! history's allocations would call every later round a rewrite; and two
//! objects over one allocation (`model_copy()` of an unchanged message) are
//! still two. The crate's marker names nothing (each pointer is
//! `Weak::new()`): noting it reads no message, so a hand-over pays no look
//! of the history it was given. A crate marker without a noted tuple of its
//! length (none is made that way) reads as references that are all dead,
//! which the comparison takes for a rewrite.

use std::sync::Weak;

use protocore::runtime::history_persist::PersistMarker;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::live::SessionStateNotice;
use pyo3::prelude::*;
use pyo3::types::{PyTuple, PyWeakrefReference};

use crate::engine::core::QueryEngineCore;

/// The key of the engine's objects under which the noted marker is kept.
pub(crate) const NOTED: &str = "\0persisted_history";

/// `weakref.ref(x)` of an object that is already gone.
fn dead_ref(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let weakref = py.import("weakref")?.getattr("ref")?;
    weakref.call1((pyo3::types::PySet::empty(py)?,))
}

#[pymethods]
impl QueryEngineCore {
    /// `persisted_history_marker` (`:4651`): weak references to the messages
    /// the store has been handed, in order; `None` when its copy is unknown.
    #[getter]
    fn persisted_history_marker(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        marker_object(slf, true)
    }
}

/// `persisted_history_marker`; `hand_out`: the host is handed it, and can
/// reach every message it names from here on (a read of the engine's own,
/// `persist_history`, hands nothing out).
pub(crate) fn marker_object(
    slf: &Bound<'_, QueryEngineCore>,
    hand_out: bool,
) -> PyResult<Py<PyAny>> {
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
        // The host can reach every message the marker names from here on.
        if hand_out && let Some(history) = slf.get().history_object(py)? {
            history.borrow().unseal_all();
        }
        return Ok(noted.into_any().unbind());
    }
    let dead = (0..len)
        .map(|_| dead_ref(py))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyTuple::new(py, dead)?.into_any().unbind())
}

#[pymethods]
impl QueryEngineCore {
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
        let refs = history
            .try_iter()?
            .map(|message| PyWeakrefReference::new(&message?))
            .collect::<PyResult<Vec<_>>>()?;
        let marker: PersistMarker = refs.iter().map(|_| Weak::new()).collect();
        slf.get()
            .objects
            .bind(py)
            .set_item(NOTED, PyTuple::new(py, refs)?)?;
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
