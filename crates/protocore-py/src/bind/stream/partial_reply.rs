// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_close_on_partial_reply(engine, messages)` of `protocore.runtime.query`
//! over the crate's (`runtime::query::stream::close_on_partial_reply`): the
//! caller's own list where nothing is added, else a new list of the caller's
//! messages and the note.

use std::sync::Arc;

use protocore::ports::DriveScope;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::query::stream::close_on_partial_reply;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use crate::bind::context_manager::common::{HostHistory, message_to_py};
use crate::bind::leaves::add_function;
use crate::engine::view::native_engine;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.query";

/// A refusal of the crate as the exception the turn raises for it.
fn raise(py: Python<'_>, error: protocore::runtime::query_engine::TurnError) -> PyErr {
    use crate::rt::drive::TurnFailure;
    match crate::engine::turn::failure(error) {
        TurnFailure::Port(e) => crate::rt::host_error::port_error_into_py(py, &e),
        TurnFailure::Raise(make) => make(py),
        TurnFailure::Cancelled => pyo3::exceptions::asyncio::CancelledError::new_err(()),
        TurnFailure::Closed => pyo3::exceptions::PyGeneratorExit::new_err(()),
        TurnFailure::Panic(message) => pyo3::panic::PanicException::new_err(message),
    }
}

/// `_close_on_partial_reply(engine, messages)` → `(messages, added)`.
#[pyfunction]
fn _close_on_partial_reply<'py>(
    engine: &Bound<'py, PyAny>,
    messages: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let host = HostHistory::read(messages)?;
    let (scope, _events) = NativeDrive::open();
    let scope: Arc<dyn DriveScope> = scope;
    let cx = native.call_cx(scope, DriveId::next());
    let (closed, added) = close_on_partial_reply(&native, &cx, host.messages.clone())
        .map_err(|error| raise(py, error))?;
    if added == 0 {
        return PyTuple::new(py, [messages.clone(), added.into_pyobject(py)?.into_any()]);
    }
    let out = PyList::empty(py);
    for object in &host.objects {
        out.append(object.bind(py))?;
    }
    for note in &closed[host.messages.len()..] {
        out.append(message_to_py(py, note)?)?;
    }
    PyTuple::new(py, [out.into_any(), added.into_pyobject(py)?.into_any()])
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_close_on_partial_reply, &ns)?)?;
    Ok(())
}
