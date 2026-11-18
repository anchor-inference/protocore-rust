// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Conversions the query-b names share.

use std::sync::Arc;

use protocore::contracts::types::ToolCall;
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{DriveScope, PortError};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::query_engine::QueryEngine;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::PyModule;

use crate::engine::core::QueryEngineCore;

pub(super) const MODULE: &str = "protocore.runtime.query";

/// The crate engine behind a native engine object; `None` for any other.
pub(super) fn native_or_none(
    engine: &Bound<'_, PyAny>,
    name: &str,
) -> PyResult<Option<QueryEngine>> {
    match engine.cast::<QueryEngineCore>() {
        Ok(core) => Ok(Some(core.get().engine(name)?.clone())),
        Err(_) => Ok(None),
    }
}

/// The crate engine behind a native engine object; any other is a
/// `TypeError` naming the function.
pub(super) fn native(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<QueryEngine> {
    native_or_none(engine, name)?.ok_or_else(|| {
        PyTypeError::new_err(format!(
            "{name} expects the native QueryEngine, got {}",
            engine
                .get_type()
                .qualname()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ))
    })
}

/// A call context of its own for a function called outside a turn: the
/// engine's ports, reached on this thread.
pub(super) fn host_cx(engine: &QueryEngine) -> CallCx {
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = scope;
    engine.call_cx(scope, DriveId::next())
}

/// A `ToolCall` of the facade (or anything with its `model_dump_json`).
pub(super) fn tool_call(obj: &Bound<'_, PyAny>) -> PyResult<ToolCall> {
    crate::compat::convert::model_from_host(obj, "protocore.contracts.types.ToolCall")
}

/// A turn event as the facade's `TurnEvent`.
pub(super) fn event(py: Python<'_>, event: TurnEvent) -> PyResult<Py<PyAny>> {
    crate::bind::leaves::events::turn_event_to_py(py, event)
}

/// An exception object of the host as the contract's error.
pub(super) fn exc(exc: &Bound<'_, PyAny>) -> PortError {
    crate::rt::host_error::port_error_from_py(exc.py(), PyErr::from_value(exc.clone()))
}

/// A contract error raised as the Python exception.
pub(super) fn raise(py: Python<'_>, error: PortError) -> PyErr {
    crate::rt::host_error::port_error_into_py(py, &error)
}

/// The query module's namespace of the extension.
pub(super) fn module<'py>(m: &Bound<'py, PyModule>) -> PyResult<Bound<'py, PyModule>> {
    crate::surface::namespace::module(m, MODULE)
}
