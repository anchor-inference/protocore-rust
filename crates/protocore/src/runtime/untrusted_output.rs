// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/untrusted_output.py @ 5e0f073.
//!
//! Outside text a tool returns, handed to the model fenced as data. The
//! fence's id is the head of the SHA-256 digest of the text inside it, so a
//! text cannot close its own fence early; the same text is fenced the same
//! way on every run.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub use crate::contracts::tools::{TOOL_OUTPUT_UNTRUSTED_METADATA_KEY, ToolOutputTrust};
use crate::ports::PortError;
use crate::runtime::tool_dispatch::DispatchOutcome;

/// The prompt template the fence is rendered from.
pub const UNTRUSTED_TOOL_OUTPUT_TEMPLATE: &str = "untrusted_tool_output";

/// Hex characters of the digest the fence carries (`_FENCE_ID_HEX`).
pub const FENCE_ID_HEX: usize = 12;

/// A prompt renderer: the template name and its context
/// (`QueryEngine.prompt_text`, or the bundled provider).
pub type Render<'a> = &'a dyn Fn(&str, &Map<String, Value>) -> Result<String, PortError>;

/// The bundled provider as a [`Render`].
pub fn bundled_render(name: &str, context: &Map<String, Value>) -> Result<String, PortError> {
    crate::prompts::bundled_prompt_provider().render_json(name, Some(context))
}

/// `fence_id(text)`: the head of the SHA-256 digest of its UTF-8 bytes.
pub fn fence_id(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let mut hex = String::with_capacity(FENCE_ID_HEX);
    for byte in digest.iter() {
        if hex.len() >= FENCE_ID_HEX {
            break;
        }
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.truncate(FENCE_ID_HEX);
    hex
}

/// The context the fence template is rendered with, in the reference's
/// keyword order.
pub fn fence_context(text: &str, tool_name: &str) -> Map<String, Value> {
    let mut context = Map::new();
    context.insert("tool_name".into(), Value::from(tool_name));
    context.insert("fence_id".into(), Value::from(fence_id(text)));
    context.insert("content".into(), Value::from(text));
    context
}

/// `fence_untrusted_output(text, *, tool_name, render=None)`; `None` renders
/// with the bundled templates.
pub fn fence_untrusted_output(
    text: &str,
    tool_name: &str,
    render: Option<Render<'_>>,
) -> Result<String, PortError> {
    let context = fence_context(text, tool_name);
    match render {
        Some(render) => render(UNTRUSTED_TOOL_OUTPUT_TEMPLATE, &context),
        None => bundled_render(UNTRUSTED_TOOL_OUTPUT_TEMPLATE, &context),
    }
}

/// `fence_overhead_text(*, tool_name, render=None)`: the fence around "".
pub fn fence_overhead_text(
    tool_name: &str,
    render: Option<Render<'_>>,
) -> Result<String, PortError> {
    fence_untrusted_output("", tool_name, render)
}

/// Whether `fence_untrusted_result` fences this outcome: marked untrusted
/// (`metadata[KEY] is True`), not parked, not empty.
pub fn wants_fence(outcome: &DispatchOutcome) -> bool {
    !(outcome.approval_required
        || outcome.ask_user_required
        || outcome.external_call_required
        || outcome.content.is_empty()
        || outcome
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get(TOOL_OUTPUT_UNTRUSTED_METADATA_KEY))
            != Some(&Value::Bool(true)))
}

/// `fence_untrusted_result(outcome, *, render=None)`: `None` when the
/// outcome is returned as it is.
pub fn fence_untrusted_result(
    outcome: &DispatchOutcome,
    render: Option<Render<'_>>,
) -> Result<Option<DispatchOutcome>, PortError> {
    if !wants_fence(outcome) {
        return Ok(None);
    }
    let fenced = fence_untrusted_output(&outcome.content, &outcome.tool_call.name, render)?;
    let mut out = outcome.clone();
    if out.canonical_content.is_none() && out.canonical_ref.is_none() {
        out.canonical_content = Some(std::mem::take(&mut out.content));
    }
    out.content = fenced;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::ToolCall;

    #[test]
    fn fence_id_is_the_digest_head() {
        assert_eq!(fence_id(""), "e3b0c44298fc");
        assert_eq!(fence_id("abc").len(), FENCE_ID_HEX);
    }

    #[test]
    fn only_marked_results_are_fenced() {
        let mut outcome = DispatchOutcome::new(ToolCall::new("web", Map::new()), true, "hi", false);
        assert!(fence_untrusted_result(&outcome, None).unwrap().is_none());
        let mut metadata = Map::new();
        metadata.insert(TOOL_OUTPUT_UNTRUSTED_METADATA_KEY.into(), Value::Bool(true));
        outcome.metadata = Some(metadata);
        let fenced = fence_untrusted_result(&outcome, None).unwrap().unwrap();
        assert!(fenced.content.contains(&fence_id("hi")));
        assert!(fenced.content.contains("hi"));
        assert_eq!(fenced.canonical_content.as_deref(), Some("hi"));
    }
}
