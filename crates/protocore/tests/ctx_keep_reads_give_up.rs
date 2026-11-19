// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A keep-reads search the engine gives up on, on one record.
//!
//! `compaction_mask_keep_reads_pattern` with a look-around runs in the
//! backtracking machine, which gives up on a text its budget does not
//! cover where Python's `re` keeps going. A give-up depends on the record,
//! not on the pattern: it keeps that record's call (its output left
//! unmasked) and the age pass goes on for every other record, as the pin's
//! does. A pattern the engine cannot read is still the pattern's error.

use std::sync::Arc;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{ContentBlock, Message, MessageRole, ToolUseBlock};
use protocore::runtime::context::compaction::{CompactionError, kept_read_ids};

/// Exponential in a backtracking engine (Python's `re` included); the
/// look-ahead puts it in the machine.
const EXPONENTIAL: &str = r"((?=a)a|(?=a)aa)*c";

fn call(id: &str, arguments: String) -> Arc<Message> {
    Arc::new(Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: "Read".into(),
            arguments_json: arguments,
        })],
    ))
}

fn rc(pattern: &str) -> LoopConstants {
    LoopConstants {
        compaction_mask_keep_reads_pattern: pattern.to_string(),
        ..LoopConstants::default()
    }
}

#[test]
fn a_record_the_search_gives_up_on_is_kept_and_the_others_are_read() {
    let history = vec![
        call("matches", "ac".into()),
        call("gives-up", "a".repeat(64)),
        call("no-match", "bbb".into()),
        call("matches-too", "c".into()),
    ];
    let kept =
        kept_read_ids(&history, &rc(EXPONENTIAL)).expect("a give-up is not the tier's error");
    let mut kept: Vec<_> = kept.into_iter().collect();
    kept.sort();
    assert_eq!(kept, ["gives-up", "matches", "matches-too"]);
}

#[test]
fn every_pass_answers_alike_for_the_records_it_can_read() {
    let history = vec![
        call("gives-up", "a".repeat(64)),
        call("no-match", "b".into()),
    ];
    for _ in 0..3 {
        let kept = kept_read_ids(&history, &rc(EXPONENTIAL)).expect("read");
        assert!(
            kept.contains("gives-up") && !kept.contains("no-match"),
            "{kept:?}"
        );
    }
}

#[test]
fn a_pattern_the_engine_cannot_read_is_still_the_patterns_error() {
    let history = vec![call("c1", "x".into())];
    match kept_read_ids(&history, &rc("(unclosed")) {
        Err(CompactionError::Pattern { .. }) => {}
        other => panic!("{other:?}"),
    }
}
