// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the transcript's
//! pairing of tool calls and results.
//!
//! `_synthesize_missing_tool_results` (`query.py:13199`) is called by the
//! turn wherever a terminal is about to be persisted - a stop before the
//! start, a stop after the round, a hook's denial, an LLM terminal - so the
//! snapshot stays pairing-valid. The skeleton refuses a history with a
//! dangling `tool_use` rather than pair it; the area writes the pairing.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolResultBlock};
use crate::ports::history::HistorySnapshot;
use crate::runtime::query_engine::{QueryEngine, TurnError};

const AREA: &str = "dispatch";

/// `_insert_tool_result_after_use(engine.history, tool_call_id=, content=,
/// is_error=, metadata=)` (`query.py:11460`): the result placed directly
/// after the assistant message that made the call; `false` when no message
/// made it. As `list.insert` on the reference, every other message stays
/// the one it was (the same allocation), so what keys by a message - a
/// change the host made in place, the facts kept with the history, the
/// snapshot's kept dump - follows it.
pub fn insert_tool_result_after_use(
    engine: &QueryEngine,
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    metadata: Map<String, Value>,
) -> bool {
    let history = engine.history();
    let Some(index) = tool_use_position(history.iter(), tool_call_id) else {
        return false;
    };
    let result = Arc::new(tool_result_message(
        tool_call_id,
        content,
        is_error,
        metadata,
    ));
    let mut rebuilt = HistorySnapshot::new();
    for (i, message) in history.iter_shared().enumerate() {
        rebuilt.push(message.clone());
        if i == index {
            rebuilt.push(result.clone());
        }
    }
    engine.set_history(rebuilt);
    true
}

/// Where `_insert_tool_result_after_use` finds the call: the index of the
/// first assistant message with a `tool_use` of `tool_call_id`.
pub fn tool_use_position<'m>(
    messages: impl IntoIterator<Item = &'m Message>,
    tool_call_id: &str,
) -> Option<usize> {
    messages.into_iter().position(|m| {
        m.role == MessageRole::Assistant
            && m.content_blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse(u) if u.tool_call_id == tool_call_id))
    })
}

/// The tool message `_insert_tool_result_after_use` places after the call.
pub fn tool_result_message(
    tool_call_id: &str,
    content: &str,
    is_error: bool,
    metadata: Map<String, Value>,
) -> Message {
    let mut block = ToolResultBlock::new(tool_call_id.to_owned(), content.to_owned());
    block.is_error = is_error;
    block.metadata = metadata;
    Message::new(MessageRole::Tool, vec![ContentBlock::ToolResult(block)])
}

/// Whether the history carries a `tool_use` no result answers - the case
/// `_synthesize_missing_tool_results` writes into.
pub fn has_dangling_tool_use(history: &HistorySnapshot) -> bool {
    let mut settled = HashSet::new();
    for m in history.iter() {
        for b in &m.content_blocks {
            if let ContentBlock::ToolResult(r) = b {
                settled.insert(r.tool_call_id.clone());
            }
        }
    }
    history.iter().any(|m| {
        m.content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse(u) if !settled.contains(&u.tool_call_id)))
    })
}

/// `_synthesize_missing_tool_results(engine.history,
/// error_content=engine.prompt_text("tool_result_interrupted"))`
/// (`query.py:13199`).
pub fn synthesize_missing_tool_results(engine: &QueryEngine) -> Result<(), TurnError> {
    let history = engine.history();
    if !has_dangling_tool_use(&history) {
        return Ok(());
    }
    // `engine.prompt_text(...)` of a host's provider is a host call, which
    // this seam has no drive context for.
    if engine.config().prompt_provider.is_some() {
        return Err(TurnError::unbuilt(
            AREA,
            "_synthesize_missing_tool_results with a host prompt provider",
        ));
    }
    let error_content = crate::prompts::bundled_prompt_provider()
        .render_json("tool_result_interrupted", Some(&serde_json::Map::new()))?;
    let mut resolved: HashSet<String> = HashSet::new();
    for m in history.iter() {
        for b in &m.content_blocks {
            if let ContentBlock::ToolResult(r) = b {
                resolved.insert(r.tool_call_id.clone());
            }
        }
    }
    let mut rebuilt: Vec<std::sync::Arc<Message>> = Vec::with_capacity(history.len() + 1);
    for at in 0..history.len() {
        let Some(message) = history.get_shared(at).cloned() else {
            continue;
        };
        let assistant = message.role == MessageRole::Assistant;
        let orphans: Vec<String> = if assistant {
            message
                .content_blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse(u) => Some(u.tool_call_id.clone()),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        rebuilt.push(message);
        for id in orphans {
            if !resolved.insert(id.clone()) {
                continue;
            }
            let mut block = ToolResultBlock::new(id, error_content.clone());
            block.is_error = true;
            rebuilt.push(std::sync::Arc::new(Message::new(
                MessageRole::Tool,
                vec![ContentBlock::ToolResult(block)],
            )));
        }
    }
    engine.set_history(rebuilt.into_iter().collect());
    Ok(())
}
