// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compaction as a retained tail the next request cannot read past.
//!
//! What is stored keeps everything. What the provider is shown is a summary,
//! the bare facts of the file operations that happened in the part being
//! dropped, and the recent turns — so the model can still say what it did to
//! which file long after the call that did it has gone.

use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::types::{ContentBlock, Message, MessageRole};

/// The read-and-write verbs of a coding backend.
///
/// Only names the historical default for a caller that predates the tenant
/// policy; the live set is read from the constants, because a backend whose
/// work is not files names its own verbs here.
pub const DEFAULT_TRACKED_TOOL_NAMES: [&str; 5] = ["Write", "Edit", "Read", "Glob", "Grep"];

/// One compaction boundary: what was dropped, and what survives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactCheckpoint {
    pub entry_id: String,
    pub summary: String,
    pub retained_from_index: i64,
    pub file_op_facts: Vec<String>,
    pub instructions: String,
    pub reason: String,
}

/// One line per tracked call, so the bare fact outlives the call itself.
pub fn collect_file_op_facts(history: &[Message], tracked_tool_names: &[String]) -> Vec<String> {
    let mut facts: Vec<String> = Vec::new();
    for message in history {
        if message.role != MessageRole::Assistant {
            continue;
        }
        for block in &message.content_blocks {
            let ContentBlock::ToolUse {
                name,
                arguments_json,
                ..
            } = block
            else {
                continue;
            };
            if !tracked_tool_names.iter().any(|tracked| tracked == name) {
                continue;
            }
            let clipped: String = arguments_json.chars().take(200).collect();
            facts.push(format!("{name}:{clipped}"));
        }
    }
    facts
}

/// Build the checkpoint for one compaction, or nothing while it is disabled.
///
/// The retained tail starts at the user turn `keep_recent_turns` back; a
/// history with no more turns than that keeps all of itself.
pub fn build_checkpoint(
    history: &[Message],
    keep_recent_turns: i64,
    instructions: &str,
    reason: &str,
    enabled: bool,
    tracked_tool_names: &[String],
) -> Option<CompactCheckpoint> {
    if !enabled {
        return None;
    }
    let user_indexes: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == MessageRole::User)
        .map(|(index, _)| index)
        .collect();
    let keep = usize::try_from(keep_recent_turns).unwrap_or(0);
    // Counted back from the end, and asking to keep none counts back to the
    // first turn rather than past the end of the list.
    let retained = if user_indexes.len() <= keep {
        0
    } else if keep == 0 {
        user_indexes[0]
    } else {
        user_indexes[user_indexes.len() - keep]
    };
    let dropped = &history[..retained];
    let mut summary_bits = vec![format!("compacted {} messages", dropped.len())];
    if !instructions.is_empty() {
        summary_bits.push(format!("focus: {instructions}"));
    }
    Some(CompactCheckpoint {
        entry_id: format!("ckpt_{}_{}", history.len(), retained),
        summary: summary_bits.join("; "),
        retained_from_index: retained as i64,
        file_op_facts: collect_file_op_facts(dropped, tracked_tool_names),
        instructions: instructions.to_string(),
        reason: reason.to_string(),
    })
}

/// The view the next request is built from: summary, facts, retained tail.
///
/// What is stored is untouched — this is a view, and the caller keeps the
/// history it already had.
pub fn apply_checkpoint(
    history: &[Message],
    checkpoint: Option<&CompactCheckpoint>,
) -> Vec<Message> {
    let Some(checkpoint) = checkpoint else {
        return history.to_vec();
    };
    let from = usize::try_from(checkpoint.retained_from_index).unwrap_or(0);
    let from = std::cmp::min(from, history.len());
    let mut body = checkpoint.summary.clone();
    if !checkpoint.file_op_facts.is_empty() {
        body.push_str("\nfile-ops:\n");
        body.push_str(&checkpoint.file_op_facts.join("\n"));
    }
    let mut out = vec![Message {
        role: MessageRole::User,
        content_blocks: vec![ContentBlock::text_block(body)],
        reasoning_content: None,
        created_at: crate::contracts::types::utc_now(),
        metadata: indexmap::IndexMap::new(),
    }];
    out.extend_from_slice(&history[from..]);
    out
}

/// Whether the prompt has grown past the room left for a reply.
pub fn overflow_should_compact(used_tokens: i64, window: i64, rc: &RuntimeConstants) -> bool {
    used_tokens > std::cmp::max(0, window - rc.compaction_reserve_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::utc_now;
    use indexmap::IndexMap;

    fn message(role: MessageRole, blocks: Vec<ContentBlock>) -> Message {
        Message {
            role,
            content_blocks: blocks,
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        }
    }

    fn call(name: &str, args: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            tool_call_id: "c1".to_string(),
            name: name.to_string(),
            arguments_json: args.to_string(),
        }
    }

    fn tracked() -> Vec<String> {
        DEFAULT_TRACKED_TOOL_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect()
    }

    #[test]
    fn disabled_builds_nothing() {
        assert!(build_checkpoint(&[], 2, "", "manual", false, &tracked()).is_none());
    }

    #[test]
    fn keeping_none_counts_back_to_the_first_turn() {
        let history = vec![
            message(MessageRole::Assistant, vec![]),
            message(MessageRole::User, vec![]),
            message(MessageRole::User, vec![]),
        ];
        let checkpoint = build_checkpoint(&history, 0, "", "manual", true, &tracked()).unwrap();
        assert_eq!(checkpoint.retained_from_index, 1);
    }

    #[test]
    fn a_short_history_retains_all_of_itself() {
        let history = vec![
            message(MessageRole::User, vec![]),
            message(MessageRole::Assistant, vec![]),
        ];
        let checkpoint = build_checkpoint(&history, 2, "", "manual", true, &tracked()).unwrap();
        assert_eq!(checkpoint.retained_from_index, 0);
        assert_eq!(checkpoint.summary, "compacted 0 messages");
    }

    #[test]
    fn the_tail_starts_at_the_user_turn_that_many_back() {
        let history = vec![
            message(MessageRole::User, vec![]),
            message(MessageRole::Assistant, vec![]),
            message(MessageRole::User, vec![]),
            message(MessageRole::Assistant, vec![]),
            message(MessageRole::User, vec![]),
        ];
        let checkpoint =
            build_checkpoint(&history, 2, "stay on topic", "auto", true, &tracked()).unwrap();
        assert_eq!(checkpoint.retained_from_index, 2);
        assert!(checkpoint.summary.contains("focus: stay on topic"));
        assert_eq!(checkpoint.entry_id, "ckpt_5_2");
    }

    #[test]
    fn only_a_tracked_call_leaves_a_fact_behind() {
        let history = vec![message(
            MessageRole::Assistant,
            vec![call("Write", "{\"path\":\"a\"}"), call("Bash", "{}")],
        )];
        let facts = collect_file_op_facts(&history, &tracked());
        assert_eq!(facts, vec!["Write:{\"path\":\"a\"}".to_string()]);
    }

    #[test]
    fn a_fact_is_clipped_before_it_is_kept() {
        let history = vec![message(
            MessageRole::Assistant,
            vec![call("Write", &"x".repeat(500))],
        )];
        let facts = collect_file_op_facts(&history, &tracked());
        assert_eq!(facts[0].chars().count(), "Write:".len() + 200);
    }

    #[test]
    fn the_view_is_the_summary_and_the_tail() {
        let history = vec![
            message(MessageRole::User, vec![ContentBlock::text_block("old")]),
            message(MessageRole::User, vec![ContentBlock::text_block("new")]),
        ];
        let checkpoint = CompactCheckpoint {
            entry_id: "c".to_string(),
            summary: "compacted 1 messages".to_string(),
            retained_from_index: 1,
            file_op_facts: vec!["Write:{}".to_string()],
            instructions: String::new(),
            reason: "manual".to_string(),
        };
        let view = apply_checkpoint(&history, Some(&checkpoint));
        assert_eq!(view.len(), 2);
        let ContentBlock::Text { text, .. } = &view[0].content_blocks[0] else {
            panic!("a text block");
        };
        assert!(text.contains("compacted 1 messages"));
        assert!(text.contains("file-ops:\nWrite:{}"));
        assert_eq!(view[1], history[1]);
    }

    #[test]
    fn no_checkpoint_copies_the_history() {
        let history = vec![message(MessageRole::User, vec![])];
        assert_eq!(apply_checkpoint(&history, None), history);
    }

    #[test]
    fn overflow_leaves_room_for_the_reply() {
        let mut rc = RuntimeConstants::default();
        rc.compaction_reserve_tokens = 100;
        assert!(overflow_should_compact(950, 1000, &rc));
        assert!(!overflow_should_compact(900, 1000, &rc));
    }
}
