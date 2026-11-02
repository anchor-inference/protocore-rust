// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Drop the bulk of a read-shaped tool result out of the next request.
//!
//! A run that read twenty files carries twenty full file bodies into every
//! subsequent prompt, and the model has already used them. Replacing the
//! unmarked ones with a short placeholder recovers that room.
//!
//! Which tools count as read-shaped is a tenant policy, not a rule of the
//! runtime: a backend whose bulky repeated results come from somewhere else
//! names those tools instead. What is stored is never touched — only the view
//! handed to the provider is rewritten — and a result already replaced by a
//! compaction placeholder is left exactly as it is.

use std::collections::HashSet;

use crate::constants::PROTOCOL_COMPACTED_TOOL_RESULT_V1;
use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::types::{ContentBlock, Message};

/// The read-shaped tools of a coding backend.
///
/// Only names the historical default for a caller that predates the tenant
/// policy; the live set is read from the constants.
pub const EVICTABLE_TOOLS: [&str; 4] = ["Read", "Grep", "read", "grep"];

/// Whether this content is already a compaction placeholder.
pub fn is_compacted_placeholder(content: &str) -> bool {
    content.contains(PROTOCOL_COMPACTED_TOOL_RESULT_V1)
}

/// The tool whose call produced the result carrying `tool_call_id`.
pub fn tool_name_for_result(history: &[Message], tool_call_id: &str) -> Option<String> {
    for message in history {
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse {
                tool_call_id: id,
                name,
                ..
            } = block
                && id == tool_call_id
            {
                return Some(name.clone());
            }
        }
    }
    None
}

/// Whether this result is marked to survive eviction.
///
/// Three markings count: the caller pinned the id for this run, the result
/// carries `retention: pinned`, or it carries a truthy `keep`.
pub fn is_pinned_result(
    tool_call_id: &str,
    metadata: &indexmap::IndexMap<String, serde_json::Value>,
    pinned_ids: &HashSet<String>,
    keep_marked: bool,
) -> bool {
    if !keep_marked {
        return false;
    }
    if pinned_ids.contains(tool_call_id) {
        return true;
    }
    if metadata.get("retention").and_then(|v| v.as_str()) == Some("pinned") {
        return true;
    }
    match metadata.get("keep") {
        Some(serde_json::Value::Bool(true)) => true,
        Some(serde_json::Value::String(text)) => text == "true",
        _ => false,
    }
}

/// Substitute the one field the placeholder template names.
fn render_placeholder(template: &str, tool_call_id: &str) -> String {
    template.replace("{tool_call_id}", tool_call_id)
}

/// Rewrite the history the provider will see, and name what was replaced.
///
/// Returns a fresh list — the input is never mutated — together with the ids
/// of the results whose content went. With the feature off, or with no tool
/// named, the history comes back copied and nothing is reported.
pub fn evict_history_for_llm(
    history: &[Message],
    rc: &RuntimeConstants,
    pinned_ids: &HashSet<String>,
) -> (Vec<Message>, Vec<String>) {
    if !rc.result_eviction_enabled {
        return (history.to_vec(), Vec::new());
    }
    let evictable: HashSet<&str> = rc
        .result_eviction_tool_names
        .iter()
        .map(String::as_str)
        .collect();
    if evictable.is_empty() {
        return (history.to_vec(), Vec::new());
    }
    let mut evicted_ids: Vec<String> = Vec::new();
    let mut rewritten: Vec<Message> = Vec::with_capacity(history.len());
    for message in history {
        let mut new_blocks: Vec<ContentBlock> = Vec::with_capacity(message.content_blocks.len());
        let mut changed = false;
        for block in &message.content_blocks {
            let ContentBlock::ToolResult {
                tool_call_id,
                content,
                is_error,
                metadata,
            } = block
            else {
                new_blocks.push(block.clone());
                continue;
            };
            if is_compacted_placeholder(content) {
                new_blocks.push(block.clone());
                continue;
            }
            let name = tool_name_for_result(history, tool_call_id);
            if !name
                .as_deref()
                .map(|n| evictable.contains(n))
                .unwrap_or(false)
            {
                new_blocks.push(block.clone());
                continue;
            }
            if is_pinned_result(
                tool_call_id,
                metadata,
                pinned_ids,
                rc.result_eviction_keep_marked,
            ) {
                new_blocks.push(block.clone());
                continue;
            }
            let mut new_metadata = metadata.clone();
            new_metadata.insert("evicted".to_string(), serde_json::Value::Bool(true));
            new_blocks.push(ContentBlock::ToolResult {
                tool_call_id: tool_call_id.clone(),
                content: render_placeholder(&rc.result_eviction_placeholder, tool_call_id),
                is_error: *is_error,
                metadata: new_metadata,
            });
            evicted_ids.push(tool_call_id.clone());
            changed = true;
        }
        if changed {
            let mut copy = message.clone();
            copy.content_blocks = new_blocks;
            rewritten.push(copy);
        } else {
            rewritten.push(message.clone());
        }
    }
    (rewritten, evicted_ids)
}

/// Cap the number of lines a tool result contributes. Zero or less is a no-op.
pub fn apply_line_cap(content: &str, max_lines: i64) -> String {
    if max_lines <= 0 {
        return content.to_string();
    }
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() as i64 <= max_lines {
        return content.to_string();
    }
    let keep = max_lines as usize;
    let mut kept: Vec<String> = lines[..keep].iter().map(|s| s.to_string()).collect();
    kept.push(format!("...[{} lines truncated]", lines.len() - keep));
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::MessageRole;
    use indexmap::IndexMap;

    fn armed() -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.result_eviction_enabled = true;
        rc.result_eviction_tool_names = vec!["Read".to_string()];
        rc.result_eviction_keep_marked = true;
        rc
    }

    fn message(blocks: Vec<ContentBlock>) -> Message {
        Message {
            role: MessageRole::User,
            content_blocks: blocks,
            reasoning_content: None,
            created_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        }
    }

    fn call(id: &str, name: &str) -> ContentBlock {
        ContentBlock::ToolUse {
            tool_call_id: id.to_string(),
            name: name.to_string(),
            arguments_json: "{}".to_string(),
        }
    }

    fn result(
        id: &str,
        content: &str,
        metadata: IndexMap<String, serde_json::Value>,
    ) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_call_id: id.to_string(),
            content: content.to_string(),
            is_error: false,
            metadata,
        }
    }

    #[test]
    fn the_feature_off_copies_the_history_untouched() {
        let rc = RuntimeConstants::default();
        let history = vec![message(vec![
            call("a", "Read"),
            result("a", "body", IndexMap::new()),
        ])];
        let (out, evicted) = evict_history_for_llm(&history, &rc, &HashSet::new());
        assert_eq!(out, history);
        assert!(evicted.is_empty());
    }

    #[test]
    fn an_unmarked_read_result_becomes_the_placeholder() {
        let rc = armed();
        let history = vec![message(vec![
            call("a", "Read"),
            result("a", "body", IndexMap::new()),
        ])];
        let (out, evicted) = evict_history_for_llm(&history, &rc, &HashSet::new());
        assert_eq!(evicted, vec!["a".to_string()]);
        let ContentBlock::ToolResult {
            content, metadata, ..
        } = &out[0].content_blocks[1]
        else {
            panic!("expected a tool result");
        };
        assert!(content.contains("a"));
        assert_eq!(
            metadata.get("evicted"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[test]
    fn a_tool_outside_the_named_set_survives() {
        let rc = armed();
        let history = vec![message(vec![
            call("a", "Bash"),
            result("a", "body", IndexMap::new()),
        ])];
        let (out, evicted) = evict_history_for_llm(&history, &rc, &HashSet::new());
        assert!(evicted.is_empty());
        assert_eq!(out, history);
    }

    #[test]
    fn a_pinned_id_survives() {
        let rc = armed();
        let history = vec![message(vec![
            call("a", "Read"),
            result("a", "body", IndexMap::new()),
        ])];
        let pinned: HashSet<String> = ["a".to_string()].into_iter().collect();
        let (_out, evicted) = evict_history_for_llm(&history, &rc, &pinned);
        assert!(evicted.is_empty());
    }

    #[test]
    fn a_retention_marking_survives() {
        let rc = armed();
        let mut metadata = IndexMap::new();
        metadata.insert("retention".to_string(), serde_json::Value::from("pinned"));
        let history = vec![message(vec![
            call("a", "Read"),
            result("a", "body", metadata),
        ])];
        let (_out, evicted) = evict_history_for_llm(&history, &rc, &HashSet::new());
        assert!(evicted.is_empty());
    }

    #[test]
    fn a_compaction_placeholder_is_left_as_it_is() {
        let rc = armed();
        let body = format!("{PROTOCOL_COMPACTED_TOOL_RESULT_V1} blob://x");
        let history = vec![message(vec![
            call("a", "Read"),
            result("a", &body, IndexMap::new()),
        ])];
        let (out, evicted) = evict_history_for_llm(&history, &rc, &HashSet::new());
        assert!(evicted.is_empty());
        assert_eq!(out, history);
    }

    #[test]
    fn an_empty_named_set_disables_eviction_by_name() {
        let mut rc = armed();
        rc.result_eviction_tool_names = Vec::new();
        let history = vec![message(vec![
            call("a", "Read"),
            result("a", "body", IndexMap::new()),
        ])];
        let (_out, evicted) = evict_history_for_llm(&history, &rc, &HashSet::new());
        assert!(evicted.is_empty());
    }

    #[test]
    fn the_line_cap_names_how_much_it_dropped() {
        let capped = apply_line_cap("a\nb\nc\nd", 2);
        assert_eq!(capped, "a\nb\n...[2 lines truncated]");
    }

    #[test]
    fn the_line_cap_is_a_no_op_at_or_under_the_limit() {
        assert_eq!(apply_line_cap("a\nb", 2), "a\nb");
        assert_eq!(apply_line_cap("a\nb", 0), "a\nb");
    }
}
