// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Helpers the dispatch binding's modules share: the facade's objects read
//! once, and the reading of the reference's messages as the pairing rules
//! see them.

use protocore::contracts::types::MessageRole;
use protocore::runtime::tool_outcomes::PairingView;
use pyo3::prelude::*;

pub(super) const TYPES: &str = "protocore.contracts.types";

/// `module.name[.attr]` of the facade, read once: classes, enum members and
/// functions the module binds at import and never rebinds.
macro_rules! facade_once {
    ($py:expr, $module:expr, $name:expr $(, $attr:expr)?) => {{
        static CELL: pyo3::sync::PyOnceLock<pyo3::Py<pyo3::PyAny>> =
            pyo3::sync::PyOnceLock::new();
        CELL.get_or_try_init($py, || -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
            let value = $crate::bind::leaves::facade_attr($py, $module, $name)?;
            $(let value = value.getattr($attr)?;)?
            Ok(value.unbind())
        })
        .map(|value| value.bind($py).clone())
    }};
}
pub(super) use facade_once;

/// One message of a host's history as the pairing rules read it: whether
/// its role `is` `MessageRole.assistant` / `MessageRole.tool`, and every
/// block that is an instance of `ToolUseBlock` or `ToolResultBlock`, with
/// the block object itself.
pub(super) struct HostMessage {
    pub(super) role: Option<MessageRole>,
    /// `(is_result, tool_call_id, block)`.
    pub(super) blocks: Vec<(bool, String, Py<PyAny>)>,
}

impl PairingView for HostMessage {
    fn role(&self) -> MessageRole {
        // A role that is neither member the rules test is read as `user`,
        // which neither rule acts on.
        self.role.unwrap_or(MessageRole::User)
    }

    fn tool_blocks(&self) -> Vec<(bool, &str)> {
        self.blocks
            .iter()
            .map(|(is_result, id, _)| (*is_result, id.as_str()))
            .collect()
    }
}

/// Read `message` (`message.role`, `message.content_blocks`) as
/// [`HostMessage`]; `with_role` reads the role too (the identity tests the
/// reference makes), else it is left `None`.
pub(super) fn host_message(message: &Bound<'_, PyAny>, with_role: bool) -> PyResult<HostMessage> {
    let py = message.py();
    let use_class = facade_once!(py, TYPES, "ToolUseBlock")?;
    let result_class = facade_once!(py, TYPES, "ToolResultBlock")?;
    let role = if with_role {
        let role = message.getattr(pyo3::intern!(py, "role"))?;
        if role.is(&facade_once!(py, TYPES, "MessageRole", "assistant")?) {
            Some(MessageRole::Assistant)
        } else if role.is(&facade_once!(py, TYPES, "MessageRole", "tool")?) {
            Some(MessageRole::Tool)
        } else {
            None
        }
    } else {
        None
    };
    let mut blocks = Vec::new();
    for block in message
        .getattr(pyo3::intern!(py, "content_blocks"))?
        .try_iter()?
    {
        let block = block?;
        let is_result = if block.is_instance(&result_class)? {
            true
        } else if block.is_instance(&use_class)? {
            false
        } else {
            continue;
        };
        let id: String = block
            .getattr(pyo3::intern!(py, "tool_call_id"))?
            .extract()?;
        blocks.push((is_result, id, block.unbind()));
    }
    Ok(HostMessage { role, blocks })
}

/// Every message of a host's history (any iterable of messages).
pub(super) fn host_history(
    history: &Bound<'_, PyAny>,
    with_role: bool,
) -> PyResult<Vec<HostMessage>> {
    history
        .try_iter()?
        .map(|message| host_message(&message?, with_role))
        .collect()
}
