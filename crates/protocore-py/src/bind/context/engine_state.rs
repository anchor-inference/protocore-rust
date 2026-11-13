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
//! * `engine.proactive_compaction_suspended` (`query_engine.py:2810`): a
//!   read-only property, `_proactive_suspension_gates_left > 0`.
//! * `engine.compact_checkpoint` (`query_engine.py:1606`): the manual
//!   checkpoint, `None` or a `CompactCheckpoint` read off the crate's value.
//!   A `CompactCheckpoint` assigned is taken by value (`to_dict()`); any
//!   other object is refused loudly, as the native engine keeps the
//!   checkpoint's fields and nothing else.

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

use protocore::runtime::query_engine::QueryEngine;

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

fn get_suspended(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let suspended = engine.with_state_host(|s| s.proactive_suspension_gates_left > 0);
    Ok(suspended.into_pyobject(py)?.to_owned().into_any().unbind())
}

/// A property without a setter, as in the reference.
fn set_suspended(_: &QueryEngine, _: &Bound<'_, PyAny>) -> PyResult<()> {
    Err(PyAttributeError::new_err(
        "property 'proactive_compaction_suspended' of 'QueryEngine' object has no setter",
    ))
}

const CHECKPOINT_MODULE: &str = "protocore.runtime.compact_checkpoint";

fn get_checkpoint(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    let Some(checkpoint) = engine.with_state_host(|s| s.compact_checkpoint.clone()) else {
        return Ok(py.None());
    };
    let raw = serde_json::Value::Object(checkpoint.to_dict());
    Ok(
        crate::bind::leaves::facade_attr(py, CHECKPOINT_MODULE, "CompactCheckpoint")?
            .call_method1(
                "from_dict",
                (crate::types::pydantic::json_to_py(py, &raw)?,),
            )?
            .unbind(),
    )
}

fn set_checkpoint(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    if value.is_none() {
        engine.with_state_host(|s| s.compact_checkpoint = None);
        return Ok(());
    }
    let class =
        crate::bind::leaves::facade_attr(value.py(), CHECKPOINT_MODULE, "CompactCheckpoint")?;
    if !value.is_instance(&class)? {
        return Err(UnbuiltError::new_err(format!(
            "protocore.runtime.query_engine.QueryEngine.compact_checkpoint = {} is not built \
             yet: the native engine keeps a CompactCheckpoint's fields, and another object \
             would not reach the turn",
            value.get_type().qualname()?
        )));
    }
    let raw = crate::types::pydantic::py_to_value(&value.call_method0("to_dict")?)?;
    let serde_json::Value::Object(raw) = raw else {
        return Err(pyo3::exceptions::PyTypeError::new_err(
            "CompactCheckpoint.to_dict() did not return a mapping",
        ));
    };
    let checkpoint = protocore::runtime::compact_checkpoint::CompactCheckpoint::from_dict(&raw);
    engine.with_state_host(|s| s.compact_checkpoint = Some(checkpoint));
    Ok(())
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
    )?;
    slot_attrs::register(
        py,
        SlotAttr {
            name: "proactive_compaction_suspended",
            area: "context",
            get: get_suspended,
            set: set_suspended,
            del: None,
        },
    )
}
