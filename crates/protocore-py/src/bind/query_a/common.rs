// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the names of this area share: the call context of a synchronous
//! call, the conversions of the turn's values and errors.

use std::sync::Arc;

use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::{DriveScope, PortError};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::query_engine::{QueryEngine, TurnError};
use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use serde::de::DeserializeOwned;

use crate::rt::drive::TurnFailure;
use crate::rt::host_error::port_error_into_py;

/// The module the names are of.
pub(super) const MODULE: &str = "protocore.runtime.query";

/// The crate engine behind a native engine object; any other object is a
/// `TypeError` naming its class.
pub(super) fn native(engine: &Bound<'_, PyAny>) -> PyResult<QueryEngine> {
    crate::engine::view::native_engine(engine)
}

/// A call context for a function the host calls synchronously: no drive,
/// so a port it reaches is called on this thread.
pub(super) fn host_cx(engine: &QueryEngine) -> CallCx {
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = scope;
    engine.call_cx(scope, DriveId::next())
}

/// A port's error as the exception the host raised, or the one the crate
/// stands for.
pub(super) fn port_err(py: Python<'_>, error: &PortError) -> PyErr {
    port_error_into_py(py, error)
}

/// A refusal of the crate as the exception the turn raises for it.
pub(super) fn turn_err(py: Python<'_>, error: TurnError) -> PyErr {
    match crate::engine::turn::failure(error) {
        TurnFailure::Port(e) => port_error_into_py(py, &e),
        TurnFailure::Raise(make) => make(py),
        TurnFailure::Cancelled => pyo3::exceptions::asyncio::CancelledError::new_err(()),
        TurnFailure::Closed => pyo3::exceptions::PyGeneratorExit::new_err(()),
        TurnFailure::Panic(message) => pyo3::panic::PanicException::new_err(message),
    }
}

/// A `TurnEvent` of the facade.
pub(super) fn event(py: Python<'_>, event: TurnEvent) -> PyResult<Py<PyAny>> {
    crate::bind::leaves::events::turn_event_to_py(py, event)
}

/// A model of the facade as the crate's serde type (`model_dump(mode="json")`).
pub(super) fn model<T: DeserializeOwned>(obj: &Bound<'_, PyAny>) -> PyResult<T> {
    let kwargs = PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    let dumped = obj.call_method("model_dump", (), Some(&kwargs))?;
    serde_json::from_value(crate::types::pydantic::json_from_py(&dumped)?)
        .map_err(|e| pyo3::exceptions::PyTypeError::new_err(e.to_string()))
}

/// A `str` argument the pin calls `method` of first: anything else fails
/// with the interpreter's `AttributeError` for that method.
pub(super) fn str_arg(value: &Bound<'_, PyAny>, method: &str) -> PyResult<String> {
    match value.cast::<PyString>() {
        Ok(s) => Ok(s.to_str()?.to_owned()),
        Err(_) => Err(PyAttributeError::new_err(format!(
            "'{}' object has no attribute '{method}'",
            value.get_type().name()?
        ))),
    }
}
