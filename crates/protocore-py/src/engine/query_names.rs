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

use protocore::ports::DriveScope;
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::runtime::query::terminal::{
    ProseGateLatches, plain_stop_answer_floor_applies as floor_applies,
    suppress_terminal_only_meta_text as suppress,
};
use protocore::runtime::query_engine::QueryEngine;

use super::view::native_engine;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.query";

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
    Ok(dict.cast::<PyDict>()?.get_item(name)?)
}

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
    Ok(engine.py().detach(|| floor_applies(&native, &cx, latches)))
}

/// `_suppress_terminal_only_meta_text(engine)`.
#[pyfunction]
#[pyo3(name = "_suppress_terminal_only_meta_text")]
fn suppress_terminal_only_meta_text(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    let native = native_engine(engine)?;
    let cx = host_cx(&native);
    Ok(engine.py().detach(|| suppress(&native, &cx)))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(plain_stop_answer_floor_applies, &ns)?)?;
    ns.add_function(wrap_pyfunction!(suppress_terminal_only_meta_text, &ns)?)?;
    Ok(())
}
