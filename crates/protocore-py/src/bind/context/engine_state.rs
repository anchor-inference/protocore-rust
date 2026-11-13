// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Engine attributes of proactive compaction's own memory, over the crate
//! engine's state.
//!
//! * `engine._idle_compaction_probe` (`query_engine.py:1314`): the last
//!   probe that found nothing to do, `(profile, rc, tuple(history))` as the
//!   pin keeps it (`query.py:2845`), or `None`. Read as the pin's tuple (the
//!   constants and messages are Python objects made from the crate's values);
//!   written with `None` only, which drops it — a probe the host built would
//!   be a tuple the native turn cannot compare against, so any other value
//!   is refused loudly.
//! * `engine.compact_checkpoint` (`query_engine.py:1606`): the manual
//!   checkpoint, `None` or a `CompactCheckpoint`. The engine and the object
//!   share one checkpoint (`SharedCheckpoint`): a `CompactCheckpoint`
//!   assigned becomes the engine's, and one read off the engine is the
//!   engine's, so a field changed on either is what the snapshot and the next
//!   request read; any other object is refused loudly, as the native engine
//!   keeps the checkpoint's fields and nothing else.

use pyo3::prelude::*;
use pyo3::types::PyTuple;

use protocore::runtime::query_engine::QueryEngine;

use crate::bind::window::checkpoint::PyCompactCheckpoint;
use crate::engine::slot_attrs::{self, SlotAttr};
use crate::surface::unbuilt::UnbuiltError;

fn get_probe(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let Some(probe) = engine.with_state_host(|s| s.idle_compaction_probe.clone()) else {
        return Ok(py.None());
    };
    let (forced, tail, llm_tiers) = probe.key;
    let profile = PyTuple::new(
        py,
        [
            forced.into_pyobject(py)?.to_owned().into_any(),
            tail.into_pyobject(py)?.into_any(),
            llm_tiers.into_pyobject(py)?.to_owned().into_any(),
        ],
    )?;
    let document = serde_json::Value::Object(probe.rc.to_document());
    let rc = crate::types::runtime_constants::loop_constants_class(py).call_method1(
        "model_validate",
        (crate::types::pydantic::json_to_py(py, &document)?,),
    )?;
    let history = probe
        .history
        .iter_shared()
        .map(|m| crate::bind::context_manager::common::message_to_py(py, m))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyTuple::new(
        py,
        [
            profile.into_any(),
            rc,
            PyTuple::new(py, history)?.into_any(),
        ],
    )?
    .into_any()
    .unbind())
}

fn set_probe(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if value.is_none() {
        engine.with_state_host(|s| s.idle_compaction_probe = None);
        return Ok(());
    }
    Err(UnbuiltError::new_err(format!(
        "protocore.runtime.query_engine.QueryEngine._idle_compaction_probe = {} is not built \
         yet: the native engine keeps the probe it took itself, and a value made elsewhere \
         would not reach the turn",
        value.get_type().qualname()?
    )))
}

fn get_checkpoint(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    match engine.with_state_host(|s| s.compact_checkpoint.clone()) {
        None => Ok(py.None()),
        Some(cell) => Ok(Py::new(py, PyCompactCheckpoint::shared(cell))?.into_any()),
    }
}

fn set_checkpoint(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if value.is_none() {
        engine.with_state_host(|s| s.compact_checkpoint = None);
        return Ok(());
    }
    let Ok(checkpoint) = value.cast::<PyCompactCheckpoint>() else {
        return Err(UnbuiltError::new_err(format!(
            "protocore.runtime.query_engine.QueryEngine.compact_checkpoint = {} is not built \
             yet: the native engine keeps a CompactCheckpoint's fields, and another object \
             would not reach the turn",
            value.get_type().qualname()?
        )));
    };
    let cell = PyCompactCheckpoint::adopt(checkpoint)?;
    engine.with_state_host(|s| s.compact_checkpoint = Some(cell));
    Ok(())
}

/// Whether two objects `engine.compact_checkpoint` read as are the same
/// checkpoint of the engine (`None` when they are not both engine
/// checkpoints): the object read last stands for the attribute while it is
/// the engine's checkpoint, and not one that merely compares equal to it.
pub(crate) fn same_checkpoint(old: &Bound<'_, PyAny>, new: &Bound<'_, PyAny>) -> Option<bool> {
    let old = old.cast::<PyCompactCheckpoint>().ok()?;
    let new = new.cast::<PyCompactCheckpoint>().ok()?;
    let (old, new) = (old.borrow(), new.borrow());
    match (old.cell(), new.cell()) {
        (Some(old), Some(new)) => Some(old.same(new)),
        (None, Some(_)) => Some(false),
        _ => None,
    }
}

pub(super) fn register(py: Python<'_>) -> PyResult<()> {
    slot_attrs::register(
        py,
        SlotAttr {
            name: "compact_checkpoint",
            area: "context",
            get: get_checkpoint,
            set: set_checkpoint,
            del: None,
        },
    )?;
    slot_attrs::register(
        py,
        SlotAttr {
            name: "_idle_compaction_probe",
            area: "context",
            get: get_probe,
            set: set_probe,
            del: None,
        },
    )
}
