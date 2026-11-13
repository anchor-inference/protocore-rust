// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_insert_tool_result_after_use` (`query.py:11460`) inserts into the
//! history list: every other message stays the one it was.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::rig;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, ToolUseBlock};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query::helpers::insert_tool_result_after_use;
use serde_json::{Map, json};

fn call(id: &str) -> Message {
    Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: "Read".into(),
            arguments_json: "{}".into(),
        })],
    )
}

#[test]
fn the_result_goes_after_its_call_and_every_other_message_is_kept() {
    let engine = rig().engine;
    let before: HistorySnapshot = [
        Message::text_message(MessageRole::User, "go"),
        call("c-1"),
        Message::text_message(MessageRole::User, "later"),
    ]
    .into_iter()
    .map(Arc::new)
    .collect();
    engine.set_history(before.clone());
    let mut metadata = Map::new();
    metadata.insert("k".into(), json!(1));
    assert!(insert_tool_result_after_use(
        &engine,
        "c-1",
        "unknown outcome",
        true,
        metadata
    ));
    let after = engine.history();
    assert_eq!(after.len(), 4);
    for (old, new) in [(0, 0), (1, 1), (2, 3)] {
        assert!(Arc::ptr_eq(
            before.get_shared(old).unwrap(),
            after.get_shared(new).unwrap()
        ));
    }
    let ContentBlock::ToolResult(result) = &after.get_shared(2).unwrap().content_blocks[0] else {
        panic!("not a tool result");
    };
    assert_eq!(
        (
            result.tool_call_id.as_str(),
            result.content.as_str(),
            result.is_error
        ),
        ("c-1", "unknown outcome", true)
    );
    assert_eq!(result.metadata.get("k"), Some(&json!(1)));
    assert!(!insert_tool_result_after_use(
        &engine,
        "nobody",
        "x",
        false,
        Map::new()
    ));
    assert_eq!(engine.history().len(), 4);
}
