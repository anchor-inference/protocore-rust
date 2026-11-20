// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The pieces every model tier shares (`compaction.py:1134-1615` @ 0e80b0c):
//! the tool-pairing units, which turns are the operator's, the summary
//! wrapper, and the span as the summariser reads it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use super::is_compaction_summary;
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{
    COMPACTION_REFERENCE_METADATA_KEY, ContentBlock, Message, MessageRole,
    OPERATOR_WORDS_METADATA_KEY, SESSION_HISTORY_SEED_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY,
};
use crate::runtime::context::carrier::carrier_header;
use crate::runtime::context::ledger::is_ledger;
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::wire_format::py_strip;

/// The smallest input cap a summariser call is given (`summariser_input_cap`).
pub const MIN_SUMMARISER_INPUT_TOKENS: i64 = 512;
/// What part of the window one summariser call may be shown.
pub const SUMMARISER_WINDOW_DIVISOR: i64 = 4;
/// Room a one-line clip keeps for its cut marker (`_clip_middle`).
const CLIP_MARKER_ROOM: i64 = 8;
/// The size the omission marker is measured at (`_clip_middle`).
const OMISSION_MARKER_SAMPLE: &str = "… [000000 lines omitted] …";
/// Below this a render cap is not halved again (`render_span_for_summary`).
const MIN_RENDER_CAP: i64 = 64;

/// `metadata.get(key) is True`.
pub(crate) fn flag_true(message: &Message, key: &str) -> bool {
    message.metadata.get(key) == Some(&Value::Bool(true))
}

/// Python truthiness of a metadata value (`bool(metadata.get(key))`).
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// The call ids of a message's tool calls (`_tool_use_ids`).
pub fn tool_use_ids(message: &Message) -> impl Iterator<Item = &str> {
    message.content_blocks.iter().filter_map(|b| match b {
        ContentBlock::ToolUse(u) => Some(u.tool_call_id.as_str()),
        _ => None,
    })
}

/// The call ids of a message's tool results (`_tool_result_ids`).
pub fn tool_result_ids(message: &Message) -> impl Iterator<Item = &str> {
    message.content_blocks.iter().filter_map(|b| match b {
        ContentBlock::ToolResult(r) => Some(r.tool_call_id.as_str()),
        _ => None,
    })
}

pub(crate) fn has_tool_result(message: &Message) -> bool {
    message
        .content_blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolResult(_)))
}

/// One atomic compaction unit (`_SummarisationUnit`): history positions that
/// are summarised or skipped together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummarisationUnit {
    /// The position the summary goes to.
    pub anchor_idx: usize,
    /// Every position of the unit, in order.
    pub indices: Vec<usize>,
}

/// The first user turn that is the task (`_first_user_turn_index`).
pub fn first_user_turn_index(history: &[Arc<Message>]) -> Option<usize> {
    history.iter().position(|m| {
        m.role == MessageRole::User
            && !flag_true(m, COMPACTION_REFERENCE_METADATA_KEY)
            && !flag_true(m, SESSION_HISTORY_SEED_METADATA_KEY)
            && !is_compaction_summary(m)
            && !is_ledger(m)
    })
}

/// Executor-seeded prior-run turns (`_session_history_seed_indices`).
pub fn session_history_seed_indices(history: &[Arc<Message>]) -> HashSet<usize> {
    flagged(history, SESSION_HISTORY_SEED_METADATA_KEY)
}

/// Frozen reference blocks (`_compaction_reference_indices`).
/// The positions of frozen reference blocks (`_compaction_reference_indices`).
pub fn compaction_reference_indices(history: &[Arc<Message>]) -> HashSet<usize> {
    flagged(history, COMPACTION_REFERENCE_METADATA_KEY)
}

fn flagged(history: &[Arc<Message>], key: &str) -> HashSet<usize> {
    history
        .iter()
        .enumerate()
        .filter(|(_, m)| flag_true(m, key))
        .map(|(i, _)| i)
        .collect()
}

struct UnionFind {
    parent: HashMap<usize, usize>,
}

impl UnionFind {
    fn find(&mut self, i: usize) -> usize {
        self.parent.entry(i).or_insert(i);
        let mut root = i;
        while self.parent[&root] != root {
            root = self.parent[&root];
        }
        let mut i = i;
        while self.parent[&i] != root {
            let next = self.parent[&i];
            self.parent.insert(i, root);
            i = next;
        }
        root
    }

    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent.insert(ra.max(rb), ra.min(rb));
        }
    }
}

/// Partition the eligible region into tool-pairing components
/// (`_build_summarisation_units`).
pub fn build_summarisation_units(
    history: &[Arc<Message>],
    eligible_upper: usize,
    protected_indices: &HashSet<usize>,
) -> Vec<SummarisationUnit> {
    let summary: Vec<bool> = history.iter().map(|m| is_compaction_summary(m)).collect();
    let mut results_by_call: indexmap::IndexMap<&str, Vec<usize>> = indexmap::IndexMap::new();
    let mut uses_by_call: indexmap::IndexMap<&str, Vec<usize>> = indexmap::IndexMap::new();
    for (idx, msg) in history.iter().enumerate() {
        if summary[idx] {
            continue;
        }
        match msg.role {
            MessageRole::Tool => {
                for id in tool_result_ids(msg) {
                    results_by_call.entry(id).or_default().push(idx);
                }
            }
            MessageRole::Assistant => {
                for id in tool_use_ids(msg) {
                    uses_by_call.entry(id).or_default().push(idx);
                }
            }
            _ => {}
        }
    }
    let mut uf = UnionFind {
        parent: HashMap::new(),
    };
    for (idx, is_summary) in summary.iter().enumerate() {
        if !is_summary {
            uf.find(idx);
        }
    }
    for (call_id, uses) in &uses_by_call {
        let mut members = uses.clone();
        if let Some(results) = results_by_call.get(call_id) {
            members.extend(results);
        }
        for other in &members[1..] {
            uf.union(members[0], *other);
        }
    }
    for (call_id, results) in &results_by_call {
        if uses_by_call.contains_key(call_id) {
            continue;
        }
        for other in &results[1..] {
            uf.union(results[0], *other);
        }
    }
    let mut components: indexmap::IndexMap<usize, Vec<usize>> = indexmap::IndexMap::new();
    for (idx, is_summary) in summary.iter().enumerate() {
        if *is_summary {
            continue;
        }
        let root = uf.find(idx);
        components.entry(root).or_default().push(idx);
    }
    let mut units = Vec::new();
    for (_, mut members) in components {
        members.sort_unstable();
        if members.iter().any(|m| *m >= eligible_upper) {
            continue;
        }
        if !protected_indices.is_empty() && members.iter().any(|m| protected_indices.contains(m)) {
            continue;
        }
        let anchor = members
            .iter()
            .copied()
            .find(|i| history[*i].role == MessageRole::Assistant)
            .or_else(|| {
                members
                    .iter()
                    .copied()
                    .find(|i| history[*i].role != MessageRole::Tool)
            });
        let Some(anchor_idx) = anchor else {
            continue;
        };
        units.push(SummarisationUnit {
            anchor_idx,
            indices: members,
        });
    }
    units.sort_by_key(|u| u.anchor_idx);
    units
}

/// The `<compacted-turn>` body of a summarised span (`_wrap_compaction_summary`).
pub fn wrap_compaction_summary(anchor_key: &str, summary_text: &str, attributes: &str) -> String {
    let extra = if attributes.is_empty() {
        String::new()
    } else {
        format!(" {attributes}")
    };
    format!("<compacted-turn id='{anchor_key}'{extra}>\n{summary_text}\n</compacted-turn>")
}

/// The estimated weight of an empty summary (`_compaction_wrapper_floor_tokens`).
pub fn compaction_wrapper_floor_tokens(anchor_key: &str, rc: &LoopConstants) -> i64 {
    let header = carrier_header(1, "summary", "");
    estimate_tokens(&wrap_compaction_summary(anchor_key, &header, ""), rc)
}

/// A turn the operator wrote (`_is_plain_operator_turn`).
pub fn is_plain_operator_turn(message: &Message) -> bool {
    if message.role != MessageRole::User || is_compaction_summary(message) {
        return false;
    }
    if is_ledger(message) {
        return false;
    }
    if truthy(message.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)) {
        return false;
    }
    if flag_true(message, COMPACTION_REFERENCE_METADATA_KEY)
        || flag_true(message, SESSION_HISTORY_SEED_METADATA_KEY)
    {
        return false;
    }
    match message.metadata.get(OPERATOR_WORDS_METADATA_KEY) {
        None | Some(Value::Null) | Some(Value::Bool(true)) => {}
        Some(_) => return false,
    }
    !has_tool_result(message)
}

/// Positions of every operator turn, oldest first (`_operator_turn_indices`).
pub fn operator_turn_indices(history: &[Arc<Message>]) -> Vec<usize> {
    history
        .iter()
        .enumerate()
        .filter(|(_, m)| is_plain_operator_turn(m))
        .map(|(i, _)| i)
        .collect()
}

/// A summary or the ledger (`_is_compaction_artefact`).
pub fn is_compaction_artefact(message: &Message) -> bool {
    is_compaction_summary(message) || is_ledger(message)
}

/// The most one summariser call is shown, in tokens (`summariser_input_cap`).
pub fn summariser_input_cap(rc: &LoopConstants) -> i64 {
    MIN_SUMMARISER_INPUT_TOKENS.max(
        rc.compaction_summariser_input_max_tokens.min(
            rc.model_context_window
                .div_euclid(SUMMARISER_WINDOW_DIVISOR),
        ),
    )
}

/// `text` within `max_tokens`, cut at whole lines around an omission marker
/// (`_clip_middle`).
pub fn clip_middle(text: &str, max_tokens: i64, rc: &LoopConstants) -> String {
    if estimate_tokens(text, rc) <= max_tokens {
        return text.to_string();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() == 1 {
        let mut head: Vec<&str> = Vec::new();
        let limit = 1.max(max_tokens - CLIP_MARKER_ROOM);
        for word in text.split(' ') {
            let mut joined = head.join(" ");
            if !head.is_empty() {
                joined.push(' ');
            }
            joined.push_str(word);
            if estimate_tokens(&joined, rc) > limit {
                break;
            }
            head.push(word);
        }
        return format!("{} … [cut]", head.join(" "));
    }
    let mut head_lines: Vec<&str> = Vec::new();
    let mut tail_lines: Vec<&str> = Vec::new();
    let mut spent = estimate_tokens(OMISSION_MARKER_SAMPLE, rc);
    let (mut lo, mut hi) = (0i64, lines.len() as i64 - 1);
    let mut take_head = true;
    let (mut head_open, mut tail_open) = (true, true);
    while lo <= hi && (head_open || tail_open) {
        if !(if take_head { head_open } else { tail_open }) {
            take_head = !take_head;
            continue;
        }
        let line = if take_head {
            lines[lo as usize]
        } else {
            lines[hi as usize]
        };
        let cost = estimate_tokens(line, rc) + 1;
        if spent + cost > max_tokens {
            if take_head {
                head_open = false;
            } else {
                tail_open = false;
            }
            take_head = !take_head;
            continue;
        }
        spent += cost;
        if take_head {
            head_lines.push(line);
            lo += 1;
        } else {
            tail_lines.push(line);
            hi -= 1;
        }
        take_head = !take_head;
    }
    let omitted = hi - lo + 1;
    if omitted <= 0 {
        return text.to_string();
    }
    let mut out: Vec<String> = head_lines.iter().map(|s| (*s).to_string()).collect();
    out.push(format!("… [{omitted} lines omitted] …"));
    out.extend(tail_lines.iter().rev().map(|s| (*s).to_string()));
    out.join("\n")
}

/// The span as the summariser reads it, within `max_tokens`
/// (`render_span_for_summary`).
pub fn render_span_for_summary<'m>(
    messages: impl IntoIterator<Item = &'m Message>,
    rc: &LoopConstants,
    tool_names: &HashMap<String, String>,
    originals: &HashMap<String, String>,
    max_tokens: i64,
) -> String {
    let mut entries: Vec<(String, String, bool)> = Vec::new();
    for message in messages {
        let role = message.role.as_str();
        for block in &message.content_blocks {
            match block {
                ContentBlock::Text(b) if !py_strip(&b.text).is_empty() => {
                    entries.push((format!("[{role}]"), py_strip(&b.text).to_string(), false));
                }
                ContentBlock::ToolUse(b) => {
                    let args = if b.arguments_json.is_empty() {
                        "{}"
                    } else {
                        b.arguments_json.as_str()
                    };
                    entries.push((
                        format!("[{role} calls {}]", b.name),
                        args.to_string(),
                        false,
                    ));
                }
                ContentBlock::ToolResult(b) => {
                    let name = tool_names
                        .get(&b.tool_call_id)
                        .map(String::as_str)
                        .unwrap_or("");
                    let mut body = originals
                        .get(&b.tool_call_id)
                        .filter(|s| !s.is_empty())
                        .or(b.canonical_content.as_ref().filter(|s| !s.is_empty()))
                        .unwrap_or(&b.content)
                        .clone();
                    if !b.images.is_empty() {
                        body = format!("{body}\n[{} image(s) returned]", b.images.len());
                    }
                    let label = format!(
                        "[output of {}{}]",
                        if name.is_empty() { "tool" } else { name },
                        if b.is_error { ", error" } else { "" }
                    );
                    entries.push((label, body, true));
                }
                ContentBlock::ImageRef(b) => {
                    entries.push((
                        format!("[{role}]"),
                        format!("[image {}]", b.mime_type),
                        false,
                    ));
                }
                _ => {}
            }
        }
    }
    if entries.is_empty() {
        return String::new();
    }
    let render = |result_cap: i64, other_cap: i64| -> String {
        entries
            .iter()
            .map(|(label, body, is_result)| {
                let cap = if *is_result { result_cap } else { other_cap };
                format!("{label} {}", clip_middle(body, cap, rc))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let (mut result_cap, mut other_cap) = (max_tokens, max_tokens);
    let mut text = render(result_cap, other_cap);
    while estimate_tokens(&text, rc) > max_tokens && result_cap > MIN_RENDER_CAP {
        result_cap = result_cap.div_euclid(2);
        text = render(result_cap, other_cap);
    }
    while estimate_tokens(&text, rc) > max_tokens && other_cap > MIN_RENDER_CAP {
        other_cap = other_cap.div_euclid(2);
        text = render(result_cap, other_cap);
    }
    clip_middle(&text, max_tokens, rc)
}

/// A history rebuilt without `drop`, with `replacements` at their positions.
pub(crate) fn rebuild(
    history: &[Arc<Message>],
    replacements: &BTreeMap<usize, Arc<Message>>,
    drop: &HashSet<usize>,
) -> Vec<Arc<Message>> {
    history
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop.contains(i))
        .map(|(i, m)| replacements.get(&i).unwrap_or(m).clone())
        .collect()
}
