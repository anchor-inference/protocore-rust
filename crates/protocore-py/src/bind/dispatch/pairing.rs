// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The two pairing repairs of `protocore.runtime.query` over a host's
//! message list:
//!
//! * `_repair_outbound_tool_pairing(messages, *, placeholder)`
//!   (`query.py:13036`): the crate's repair; a message it kept as it was is
//!   the caller's own object, one it built is a new `Message`;
//! * `_synthesize_missing_tool_results(history, *, error_content)`
//!   (`query.py:13199`): the crate says where an orphaned call gets its
//!   error result, and the list is rebuilt in place around the caller's own
//!   objects; the number inserted is returned.

use std::sync::Arc;

use protocore::contracts::types::{
    ContentBlock, ContractModel, Message, MessageRole, ToolResultBlock,
};
use protocore::runtime::query::dispatch::missing_tool_results;
use protocore::runtime::query::request::repair_outbound_tool_pairing;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::surface::namespace;
use crate::types::pydantic::{json_from_py, json_to_py};

const MODULE: &str = "protocore.runtime.query";

/// A host `Message` as the crate's.
fn message_of(obj: &Bound<'_, PyAny>) -> PyResult<Arc<Message>> {
    let kwargs = PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    let dumped = obj.call_method("model_dump", (), Some(&kwargs))?;
    Message::from_json(json_from_py(&dumped)?)
        .map(Arc::new)
        .map_err(|e| PyTypeError::new_err(format!("not a Message: {e}")))
}

/// The crate's `Message` as the facade's.
fn message_to_py(py: Python<'_>, message: &Message) -> PyResult<Py<PyAny>> {
    let json = serde_json::to_value(message)
        .map_err(|e| PyTypeError::new_err(format!("Message does not serialise: {e}")))?;
    let class = crate::bind::leaves::facade_attr(py, "protocore.contracts.types", "Message")?;
    Ok(class
        .call_method1("model_validate", (json_to_py(py, &json)?,))?
        .unbind())
}

/// `_repair_outbound_tool_pairing(messages, *, placeholder)`.
#[pyfunction]
#[pyo3(name = "_repair_outbound_tool_pairing", signature = (messages, *, placeholder))]
fn repair_outbound_tool_pairing_py<'py>(
    messages: &Bound<'py, PyAny>,
    placeholder: &str,
) -> PyResult<Bound<'py, PyList>> {
    let py = messages.py();
    let mut objects = Vec::new();
    let mut natives = Vec::new();
    for item in messages.try_iter()? {
        let item = item?;
        natives.push(message_of(&item)?);
        objects.push(item);
    }
    let repaired = repair_outbound_tool_pairing(natives.clone(), placeholder);
    let out = PyList::empty(py);
    for message in &repaired {
        match natives.iter().position(|n| Arc::ptr_eq(n, message)) {
            Some(at) => out.append(&objects[at])?,
            None => out.append(message_to_py(py, message)?)?,
        }
    }
    Ok(out)
}

/// `_synthesize_missing_tool_results(history, *, error_content)`.
#[pyfunction]
#[pyo3(name = "_synthesize_missing_tool_results", signature = (history, *, error_content))]
fn synthesize_missing_tool_results_py(
    history: &Bound<'_, PyAny>,
    error_content: &str,
) -> PyResult<usize> {
    let py = history.py();
    let mut objects = Vec::new();
    let mut natives = Vec::new();
    for item in history.try_iter()? {
        let item = item?;
        natives.push(message_of(&item)?);
        objects.push(item);
    }
    let plan = missing_tool_results(&natives);
    if plan.is_empty() {
        return Ok(0);
    }
    let rebuilt = PyList::empty(py);
    let mut next = plan.iter().peekable();
    for (at, object) in objects.iter().enumerate() {
        rebuilt.append(object)?;
        while let Some((_, id)) = next.next_if(|(owner, _)| *owner == at) {
            let mut block = ToolResultBlock::new(id.clone(), error_content);
            block.is_error = true;
            let message = Message::new(MessageRole::Tool, vec![ContentBlock::ToolResult(block)]);
            rebuilt.append(message_to_py(py, &message)?)?;
        }
    }
    history.set_item(pyo3::types::PySlice::full(py), rebuilt)?;
    Ok(plan.len())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_function(wrap_pyfunction!(repair_outbound_tool_pairing_py, &ns)?)?;
    ns.add_function(wrap_pyfunction!(synthesize_missing_tool_results_py, &ns)?)?;
    Ok(())
}
