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
//!   read off the native engine's state, the one the turn spends and the
//!   engine's slots write. The terminal tool's schema is read through the
//!   engine's tool registry port, on this thread.

use std::sync::Arc;

use pyo3::prelude::*;

use protocore::ports::drive::{CallCx, Delivery, DriveId, NativeDrive};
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

/// The prose gate's latches as the native engine keeps them: the same
/// `EngineState` fields `AnswerFloorPolicy` reads and spends, and the
/// engine's slots `_finalize_prose_gate_used` /
/// `_pointer_answer_repair_attempts` write.
fn latches(engine: &QueryEngine) -> ProseGateLatches {
    engine.with_state_host(|s| ProseGateLatches {
        used: s.finalize_prose_gate_used,
        pointer_attempts: s.pointer_answer_repair_attempts,
    })
}

/// `_plain_stop_answer_floor_applies(engine)`.
#[pyfunction]
#[pyo3(name = "_plain_stop_answer_floor_applies")]
fn plain_stop_answer_floor_applies(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native_engine(engine)?;
    let latches = latches(&native);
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
    open_prepared_turn(engine, true, Delivery::Projected)
}

/// The prepared turn of `engine` as the bridge's stream, with the per-turn
/// reset made first when `reset` (`_query`) or left to the caller
/// (`_projected_turn_events`, `_query_raw`), its events delivered as
/// `delivery` says.
pub(crate) fn open_prepared_turn(
    engine: &Bound<'_, PyAny>,
    reset: bool,
    delivery: Delivery,
) -> PyResult<Py<crate::rt::turn_stream::TurnStream>> {
    let (native, config, weak) = prepared_parts(engine, "_query")?;
    if reset {
        native.with_state_host(protocore::runtime::query_engine::rearm::reset_per_turn_state);
    }
    let body = super::turn::EngineTurn::prepared(native, config, weak, delivery);
    Py::new(
        engine.py(),
        crate::rt::turn_stream::TurnStream::new(Box::new(body)),
    )
}

/// `_stream_one_assistant_message(engine, context)` (`query.py:3559`) as the
/// bridge's stream: the loop of assistant messages for `context`, its
/// events raw.
pub(crate) fn open_assistant_messages(
    engine: &Bound<'_, PyAny>,
    context: &Bound<'_, PyAny>,
) -> PyResult<Py<crate::rt::turn_stream::TurnStream>> {
    let (native, config, weak) = prepared_parts(engine, "_stream_one_assistant_message")?;
    let context = crate::bind::stream::PyRoundContext::of(&native, context)?;
    let body = super::turn::EngineTurn::assistant_messages(native, config, weak, context);
    Py::new(
        engine.py(),
        crate::rt::turn_stream::TurnStream::new(Box::new(body)),
    )
}

/// The native engine of `engine`, its config object and `weakref.ref(engine)`,
/// after the refusals every prepared drive makes.
fn prepared_parts(
    engine: &Bound<'_, PyAny>,
    name: &str,
) -> PyResult<(QueryEngine, Py<PyAny>, Py<PyAny>)> {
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
    super::core::refuse_unread_class_seams(&engine.get_type())?;
    core.get().refuse_replaced_manager_methods(py)?;
    let (native, weak) = core.get().native_and_weak(py, name)?;
    let config = engine.getattr("config")?.unbind();
    Ok((native, config, weak))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(_open_prepared_turn, &ns)?)?;
    ns.add_function(wrap_pyfunction!(plain_stop_answer_floor_applies, &ns)?)?;
    ns.add_function(wrap_pyfunction!(suppress_terminal_only_meta_text, &ns)?)?;
    Ok(())
}
