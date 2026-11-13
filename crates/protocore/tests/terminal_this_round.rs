// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_this_round_messages` (`query.py:7631`) has one reading of "a caller's
//! message": a user message whose `SYNTHETIC_RECOVERY_METADATA_KEY` is
//! falsy as Python reads it, and that is not a record of compaction.

use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY, ToolResultBlock,
};
use protocore::runtime::query::policies::produced_output_in;
use protocore::runtime::query::this_round_start;
use serde_json::{Value, json};

fn user(text: &str, synthetic: Option<Value>) -> Message {
    let mut message = Message::text_message(MessageRole::User, text);
    if let Some(value) = synthetic {
        message
            .metadata
            .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), value);
    }
    message
}

fn tool_result() -> Message {
    Message::new(
        MessageRole::Tool,
        vec![ContentBlock::ToolResult(ToolResultBlock::new(
            "c1".to_string(),
            "done".to_string(),
        ))],
    )
}

#[test]
fn a_falsy_synthetic_mark_is_a_callers_message_for_both_readers() {
    for falsy in [json!(0), json!([]), json!({}), json!(false), json!("")] {
        let history = [
            user("q", None),
            tool_result(),
            user("next", Some(falsy.clone())),
        ];
        assert_eq!(this_round_start(history.iter()), 3, "{falsy}");
        let refs: Vec<&Message> = history.iter().collect();
        assert!(!produced_output_in(&refs), "{falsy} started no round");
    }
    for truthy in [json!(1), json!("continue"), json!(true)] {
        let history = [
            user("q", None),
            tool_result(),
            user("nudge", Some(truthy.clone())),
        ];
        assert_eq!(this_round_start(history.iter()), 1, "{truthy}");
        let refs: Vec<&Message> = history.iter().collect();
        assert!(produced_output_in(&refs), "{truthy}");
    }
}
