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

use crate::contracts::types::ContentBlock;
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
    if has_dangling_tool_use(&engine.history()) {
        return Err(TurnError::unbuilt(
            AREA,
            "_synthesize_missing_tool_results over a dangling tool_use",
        ));
    }
    Ok(())
}
