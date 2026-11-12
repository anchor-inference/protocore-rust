// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` that say what a delegation
//! call costs the run tree:
//!
//! * `_tool_is_delegation(engine, tool_call)` (`query.py:6581`): the
//!   crate's predicate over the engine's tool registry and roles;
//! * `_resolve_run_work_ledger(engine)` (`query.py:7107`):
//!   `engine.run_state.ensure_run_work_ledger(engine.config.rc)`, on the
//!   host's object of the run state, so the ledger it returns is the one the
//!   run state holds (the crate's handle is the same `Arc`).

use std::sync::Arc;

use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{DriveScope, PortError};
use protocore::runtime::query::dispatch::tool_is_delegation;
use protocore::runtime::query_engine::QueryEngine;
use pyo3::prelude::*;

use crate::engine::view::native_engine;
use crate::rt::host_error::port_error_into_py;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.query";

/// A call context for a predicate the host calls synchronously: no drive,
/// so a port it reaches is called on this thread.
fn host_cx(engine: &QueryEngine) -> CallCx {
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = scope;
    engine.call_cx(scope, DriveId::next())
}

/// A `ToolCall` of the facade as the crate's (`model_dump(mode="json")`).
fn host_tool_call(obj: &Bound<'_, PyAny>) -> PyResult<protocore::contracts::types::ToolCall> {
    let kwargs = pyo3::types::PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    let dumped = obj.call_method("model_dump", (), Some(&kwargs))?;
    serde_json::from_value(crate::types::pydantic::json_from_py(&dumped)?)
        .map_err(|e| pyo3::exceptions::PyTypeError::new_err(e.to_string()))
}

/// `_tool_is_delegation(engine, tool_call)`.
#[pyfunction]
#[pyo3(name = "_tool_is_delegation")]
fn tool_is_delegation_py(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let native = native_engine(engine)?;
    let call = host_tool_call(tool_call)?;
    let cx = host_cx(&native);
    let answer = engine
        .py()
        .detach(|| tool_is_delegation(&native, &cx, &call));
    answer.map_err(|e| port_error_into_py(engine.py(), &PortError::from(e)))
}

/// `_resolve_run_work_ledger(engine)`.
#[pyfunction]
#[pyo3(name = "_resolve_run_work_ledger")]
fn resolve_run_work_ledger<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let rc = engine.getattr("config")?.getattr("rc")?;
    engine
        .getattr("run_state")?
        .call_method1("ensure_run_work_ledger", (rc,))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(tool_is_delegation_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(resolve_run_work_ledger, &ns)?)?;
    Ok(())
}
