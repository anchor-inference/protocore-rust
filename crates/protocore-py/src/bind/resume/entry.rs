// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `resume(engine, snapshot, ...)` (`query.py:2067`) and the closing of a
//! parked call it does itself: `_abandon_pending_approval` (`:2226`),
//! `_settle_parked_call` (`:11104`), `_message_text` (`:10987`).
//!
//! The steps are the crate's (`runtime/query/resume.rs`); the entry is the
//! async generator of `entry.py` over them, the shape the reference's is.

use std::ffi::CString;

use protocore::contracts::types::Message;
use protocore::runtime::query::resume::{
    abandon_pending_approval, message_text, settle_parked_call,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

use crate::compat::convert::FromHost;
use crate::engine::core::QueryEngineCore;

const MODULE: &str = "protocore.runtime.query";

/// The Python half of `resume` (`entry.py`).
const ENTRY_SOURCE: &str = include_str!("entry.py");

fn engine_of(
    engine: &Bound<'_, PyAny>,
    name: &str,
) -> PyResult<protocore::runtime::query_engine::QueryEngine> {
    Ok(engine
        .cast::<QueryEngineCore>()?
        .get()
        .engine(name)?
        .clone())
}

/// `_abandon_pending_approval(engine, tool_call_id)`.
#[pyfunction]
#[pyo3(name = "_abandon_pending_approval")]
fn abandon_pending_approval_py(engine: &Bound<'_, PyAny>, tool_call_id: &str) -> PyResult<()> {
    abandon_pending_approval(
        &engine_of(engine, "_abandon_pending_approval")?,
        tool_call_id,
    );
    Ok(())
}

/// `_settle_parked_call(engine, *, tool_call_id, content, is_error,
/// operator_reply=False)`.
#[pyfunction]
#[pyo3(
    name = "_settle_parked_call",
    signature = (engine, *, tool_call_id, content, is_error, operator_reply = false)
)]
fn settle_parked_call_py(
    engine: &Bound<'_, PyAny>,
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    operator_reply: bool,
) -> PyResult<()> {
    settle_parked_call(
        &engine_of(engine, "_settle_parked_call")?,
        tool_call_id,
        content,
        is_error,
        operator_reply,
    );
    Ok(())
}

/// `_message_text(message)`.
#[pyfunction]
#[pyo3(name = "_message_text")]
fn message_text_py(message: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(message_text(&Message::from_host(message)?))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(abandon_pending_approval_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(settle_parked_call_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(message_text_py, &ns)?)?;
    let source = CString::new(ENTRY_SOURCE).map_err(|e| PyValueError::new_err(e.to_string()))?;
    let entry = PyModule::from_code(
        py,
        &source,
        c"<protocore._rs: query.resume>",
        c"protocore._rs_query_resume",
    )?;
    entry.delattr("__file__")?;
    let resume = entry.getattr("build")?.call1((&ns,))?;
    ns.add("resume", resume)?;
    Ok(())
}
