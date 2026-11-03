// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Eviction resolves tool names with one walk over the transcript per pass,
//! however many results it evicts (the reference's test counts the walks by
//! patching the module; the crate counts them itself).

use std::collections::HashSet;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::ToolRoleMap;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, ToolResultBlock, ToolUseBlock,
};
use protocore::ports::PortError;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::result_eviction::{evict_history_for_llm, tool_name_walks};
use serde_json::{Map, Value};

const MESSAGES: usize = 12;
const BLOCKS_PER_MESSAGE: usize = 4;

#[test]
fn eviction_walks_the_transcript_for_names_once_per_pass() {
    let mut history = HistorySnapshot::new();
    for m in 0..MESSAGES {
        let ids: Vec<String> = (0..BLOCKS_PER_MESSAGE)
            .map(|b| format!("c{m}_{b}"))
            .collect();
        history.push(Message::new(
            MessageRole::Assistant,
            ids.iter()
                .map(|id| {
                    ContentBlock::ToolUse(ToolUseBlock {
                        tool_call_id: id.clone(),
                        name: "Read".into(),
                        arguments_json: "{}".into(),
                    })
                })
                .collect(),
        ));
        history.push(Message::new(
            MessageRole::Tool,
            ids.iter()
                .map(|id| ContentBlock::ToolResult(ToolResultBlock::new(id.clone(), "body")))
                .collect(),
        ));
    }
    let rc = LoopConstants {
        result_eviction_enabled: true,
        result_eviction_tool_names: vec!["Read".into()],
        ..LoopConstants::default()
    };
    let mut render =
        |_: &str, _: &Map<String, Value>| -> Result<String, PortError> { Ok("x".into()) };
    let before = tool_name_walks();
    let (_, evicted) = evict_history_for_llm(
        &history,
        &rc,
        &mut render,
        &HashSet::new(),
        &ToolRoleMap::default(),
    )
    .unwrap();
    assert_eq!(evicted.len(), MESSAGES * BLOCKS_PER_MESSAGE);
    assert_eq!(tool_name_walks() - before, 1);
}
