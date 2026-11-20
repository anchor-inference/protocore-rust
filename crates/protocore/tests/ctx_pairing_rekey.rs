// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The outbound pairing repair reads a stored history whose calls repeat an
//! id back whole (the reference's
//! `test_query_tool_pairing_repair.py::test_a_repeated_tool_use_id_is_rekeyed_not_dropped`):
//! the later call is given an id of its own and each result is paired with
//! the oldest call of its id that has none, where the repair kept only the
//! first call and dropped the later one with its result.

use std::sync::Arc;

use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, ToolResultBlock, ToolUseBlock,
};
use protocore::runtime::query::request::repair_outbound_tool_pairing;
use serde_json::{Value, json};

fn stored(id: &str, value: &str) -> [Message; 2] {
    [
        Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: id.into(),
                name: "Note".into(),
                arguments_json: json!({"v": value}).to_string(),
            })],
        ),
        Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(
                id,
                format!("noted {value}"),
            ))],
        ),
    ]
}

/// `(call id, value, result)` of every call, in order, each with the first
/// result of its id.
fn pairs(messages: &[Arc<Message>]) -> Vec<(String, String, String)> {
    let mut results: std::collections::HashMap<String, String> = Default::default();
    for message in messages {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(r) = block {
                results
                    .entry(r.tool_call_id.clone())
                    .or_insert(r.content.clone());
            }
        }
    }
    messages
        .iter()
        .flat_map(|m| m.content_blocks.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolUse(u) => {
                let v: Value = serde_json::from_str(&u.arguments_json).unwrap();
                Some((
                    u.tool_call_id.clone(),
                    v["v"].as_str().unwrap_or_default().to_owned(),
                    results.get(&u.tool_call_id).cloned().unwrap_or_default(),
                ))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn the_pairing_repair_rekeys_a_repeated_call_instead_of_dropping_it() {
    let mut messages: Vec<Arc<Message>> = Vec::new();
    for message in stored("c", "a").into_iter().chain(stored("c", "b")) {
        messages.push(Arc::new(message));
    }
    let repaired = repair_outbound_tool_pairing(messages, "missing");
    let pairs = pairs(&repaired);
    assert_eq!(
        pairs,
        vec![
            ("c".to_owned(), "a".to_owned(), "noted a".to_owned()),
            ("c_2".to_owned(), "b".to_owned(), "noted b".to_owned()),
        ]
    );
    assert_eq!(repaired.len(), 4);
}

#[test]
fn a_list_without_a_repeat_keeps_the_callers_call() {
    let messages: Vec<Arc<Message>> = stored("c", "a").into_iter().map(Arc::new).collect();
    let repaired = repair_outbound_tool_pairing(messages.clone(), "missing");
    // The call is the caller's own message; its result is emitted afresh
    // right after it, as every result is.
    assert!(Arc::ptr_eq(&repaired[0], &messages[0]));
    assert_eq!(
        pairs(&repaired),
        vec![("c".to_owned(), "a".to_owned(), "noted a".to_owned())]
    );
}
