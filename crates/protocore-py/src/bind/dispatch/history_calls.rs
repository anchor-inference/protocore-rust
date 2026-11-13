// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` that look a call up in the
//! history by its id: the call's tool name, whether history answers it and
//! whether that answer ended the run (`query.py:7744`, `:7781`, `:7791`).
//!
//! They take the reference's duck-typed engine (anything with `history`
//! and `config`) and read it the way the reference does; the module's
//! other names they call (`tool_name_for_result`, the terminal key) are
//! looked up on the facade module at the call, as the reference's globals
//! are.

use pyo3::prelude::*;
use pyo3::types::PyBool;

use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.runtime.query";
const TYPES: &str = "protocore.contracts.types";

/// `_tool_name_for_call_id(engine, tool_call_id)`: the tool name behind the
/// id in this engine's history, or `None`.
#[pyfunction]
fn _tool_name_for_call_id<'py>(
    engine: &Bound<'py, PyAny>,
    tool_call_id: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    facade_attr(py, MODULE, "tool_name_for_result")?
        .call1((engine.getattr("history")?, tool_call_id))
}

/// `_history_has_tool_result(engine, tool_call_id)`.
#[pyfunction]
fn _history_has_tool_result(
    engine: &Bound<'_, PyAny>,
    tool_call_id: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let py = engine.py();
    let result_block = facade_attr(py, TYPES, "ToolResultBlock")?;
    for message in engine.getattr("history")?.try_iter()? {
        for block in message?.getattr("content_blocks")?.try_iter()? {
            let block = block?;
            if block.is_instance(&result_block)?
                && block.getattr("tool_call_id")?.eq(tool_call_id)?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `_history_tool_result_is_terminal(engine, tool_call_id)`: the latest
/// result of the call is a successful terminal one, of the declared
/// terminal tool when one is configured.
#[pyfunction]
fn _history_tool_result_is_terminal(
    engine: &Bound<'_, PyAny>,
    tool_call_id: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let py = engine.py();
    let result_block = facade_attr(py, TYPES, "ToolResultBlock")?;
    let history: Vec<Bound<'_, PyAny>> = engine
        .getattr("history")?
        .try_iter()?
        .collect::<PyResult<_>>()?;
    for message in history.iter().rev() {
        let blocks: Vec<Bound<'_, PyAny>> = message
            .getattr("content_blocks")?
            .try_iter()?
            .collect::<PyResult<_>>()?;
        for block in blocks.iter().rev() {
            if !(block.is_instance(&result_block)?
                && block.getattr("tool_call_id")?.eq(tool_call_id)?)
            {
                continue;
            }
            let key = facade_attr(py, MODULE, "TERMINAL_TOOL_METADATA_KEY")?;
            if block.getattr("is_error")?.is_truthy()?
                || !block
                    .getattr("metadata")?
                    .call_method1("get", (key,))?
                    .is(PyBool::new(py, true))
            {
                return Ok(false);
            }
            let expected = engine
                .getattr("config")?
                .getattr("expected_terminal_tool")?;
            if expected.is_none() {
                return Ok(true);
            }
            return facade_attr(py, MODULE, "_tool_name_for_call_id")?
                .call1((engine, tool_call_id))?
                .eq(expected);
        }
    }
    Ok(false)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    for function in [
        wrap_pyfunction!(_tool_name_for_call_id, &ns)?,
        wrap_pyfunction!(_history_has_tool_result, &ns)?,
        wrap_pyfunction!(_history_tool_result_is_terminal, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
