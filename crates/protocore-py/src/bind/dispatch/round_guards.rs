// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` the round calls around its
//! tool calls, over the native engine: `_block_identical_tools`
//! (`query.py:1304`) and `_unload_tools_over_cap` (`:11500`).

use protocore::contracts::types::ToolCall;
use protocore::runtime::query::compaction_round::unload_tools_over_cap;
use protocore::runtime::query::policies::block_identical_tools;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyTuple};

use crate::bind::leaves::add_function;
use crate::bind::leaves::events::turn_event_to_py;
use crate::compat::convert::model_from_host;
use crate::engine::view::native_engine;
use crate::rt::host_error::port_error_into_py;

const MODULE: &str = "protocore.runtime.query";

/// `_block_identical_tools(engine, tool_calls, nudge_index=0)`: the calls
/// that may run (the caller's own objects, in its order) and the events of
/// the ones the identical-call limit answered.
#[pyfunction]
#[pyo3(signature = (engine, tool_calls, nudge_index=0))]
fn _block_identical_tools<'py>(
    engine: &Bound<'py, PyAny>,
    tool_calls: &Bound<'py, PyAny>,
    nudge_index: i64,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = engine.py();
    let native = native_engine(engine)?;
    let executable = PyList::empty(py);
    let events = PyList::empty(py);
    // One call at a time: each call's count is taken before the next one's,
    // exactly as the reference's loop does, and the caller's object is
    // handed back for a call that may run.
    for call in tool_calls.try_iter()? {
        let call = call?;
        let read: ToolCall = model_from_host(&call, "protocore.contracts.types.ToolCall")?;
        let (runs, fired) =
            block_identical_tools(&native, std::slice::from_ref(&read), nudge_index)
                .map_err(|error| port_error_into_py(py, &error))?;
        if !runs.is_empty() {
            executable.append(&call)?;
        }
        for event in fired {
            events.append(turn_event_to_py(py, event)?)?;
        }
    }
    PyTuple::new(py, [executable.into_any(), events.into_any()])
}

/// `_unload_tools_over_cap(engine, *, reason)`.
#[pyfunction]
#[pyo3(signature = (engine, *, reason))]
fn _unload_tools_over_cap(engine: &Bound<'_, PyAny>, reason: &str) -> PyResult<()> {
    let native = native_engine(engine)?;
    unload_tools_over_cap(&native, reason);
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    for function in [
        wrap_pyfunction!(_block_identical_tools, &ns)?,
        wrap_pyfunction!(_unload_tools_over_cap, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
