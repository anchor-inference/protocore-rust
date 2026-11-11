// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` the pin's tests call, bound to
//! the crate's functions over the engine object's native engine.
//!
//! * `_plain_stop_answer_floor_applies(engine)` (`query.py:8930`) and
//! * `_suppress_terminal_only_meta_text(engine)` (`query.py:7815`):
//!   `query::terminal`'s predicates. The prose gate's latches
//!   (`_finalize_prose_gate_used`, `_pointer_answer_repair_attempts`) are
//!   attributes only a host sets on the wheel's engine, so they are read off
//!   the instance with the values the pin's constructor gives them (`False`,
//!   `0`). The terminal tool's schema is read through the engine's tool
//!   registry port, on this thread.

use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::PyDict;

use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{DriveScope, PortError};
use protocore::runtime::query::terminal::{
    ProseGateLatches, plain_stop_answer_floor_applies as floor_applies,
    suppress_terminal_only_meta_text as suppress,
};
use protocore::runtime::query_engine::QueryEngine;

use super::view::native_engine;
use crate::rt::host_error::port_error_into_py;
use crate::surface::namespace;

pub(crate) const MODULE: &str = "protocore.runtime.query";

/// A call context for a predicate the host calls synchronously: no drive,
/// so a port it reaches is called on this thread.
fn host_cx(engine: &QueryEngine) -> CallCx {
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = scope;
    engine.call_cx(scope, DriveId::next())
}

/// `engine.<name>` as the instance holds it, or `default` (the value the
/// pin's constructor sets).
fn instance_attr<'py>(
    engine: &Bound<'py, PyAny>,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let dict = engine.getattr("__dict__")?;
    dict.cast::<PyDict>()?.get_item(name)
}

/// The prose gate's latches, which the wheel's engine keeps nowhere but the
/// instance: the engine's `__setattr__` lets a host put them there (they are
/// read here), and the snapshot refuses a value it would not carry. Once the
/// native turn keeps them, each becomes a slot and leaves this list.
pub(crate) const INSTANCE_LATCHES: &[&str] = &[
    "_finalize_prose_gate_used",
    "_pointer_answer_repair_attempts",
];

fn latches(engine: &Bound<'_, PyAny>) -> PyResult<ProseGateLatches> {
    let used = match instance_attr(engine, "_finalize_prose_gate_used")? {
        Some(value) => value.is_truthy()?,
        None => false,
    };
    let pointer_attempts = match instance_attr(engine, "_pointer_answer_repair_attempts")? {
        Some(value) => value.extract()?,
        None => 0,
    };
    Ok(ProseGateLatches {
        used,
        pointer_attempts,
    })
}

/// `_plain_stop_answer_floor_applies(engine)`.
#[pyfunction]
#[pyo3(name = "_plain_stop_answer_floor_applies")]
fn plain_stop_answer_floor_applies(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native_engine(engine)?;
    let latches = latches(engine)?;
    let cx = host_cx(&native);
    let applies = engine.py().detach(|| floor_applies(&native, &cx, latches));
    applies.map_err(|e| port_error_into_py(engine.py(), &PortError::from(e)))
}

/// `_suppress_terminal_only_meta_text(engine)`.
#[pyfunction]
#[pyo3(name = "_suppress_terminal_only_meta_text")]
fn suppress_terminal_only_meta_text(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native_engine(engine)?;
    let cx = host_cx(&native);
    let suppressed = engine.py().detach(|| suppress(&native, &cx));
    suppressed.map_err(|e| port_error_into_py(engine.py(), &PortError::from(e)))
}

/// The native half of `_query(engine)` (`query.py:2249`): the per-turn
/// state reset now, as the reference resets it when `_query` is called,
/// then the turn as the bridge's stream, driven without admission,
/// snapshots or `_current_turn_task` when the generator is first advanced.
#[pyfunction]
fn _open_prepared_turn(
    engine: &Bound<'_, PyAny>,
) -> PyResult<Py<crate::rt::turn_stream::TurnStream>> {
    let py = engine.py();
    let core = engine.cast::<super::core::QueryEngineCore>().map_err(|_| {
        pyo3::exceptions::PyTypeError::new_err(format!(
            "expected the native QueryEngine, got {}",
            engine
                .get_type()
                .qualname()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ))
    })?;
    let (native, weak) = core.get().native_and_weak(py, "_query")?;
    native.with_state_host(protocore::runtime::query_engine::rearm::reset_per_turn_state);
    let config = engine.getattr("config")?.unbind();
    let body = super::turn::EngineTurn::prepared(native, config, weak);
    Py::new(py, crate::rt::turn_stream::TurnStream::new(Box::new(body)))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(_open_prepared_turn, &ns)?)?;
    ns.add_function(wrap_pyfunction!(plain_stop_answer_floor_applies, &ns)?)?;
    ns.add_function(wrap_pyfunction!(suppress_terminal_only_meta_text, &ns)?)?;
    Ok(())
}
