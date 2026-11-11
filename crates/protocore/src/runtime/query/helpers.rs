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

use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolResultBlock};
use crate::ports::history::HistorySnapshot;
use crate::runtime::query_engine::{QueryEngine, TurnError};

const AREA: &str = "dispatch";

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
