// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/stale_result_trim.py @ 0e80b0c.
//!
//! Cut down the tool results the run has already finished reading: keep the
//! head and the lines that identify the result, say what was cut. Age, not
//! size alone; batches that pay for the cache miss; sticky once cut; net
//! savings; identity lines survive. The request view only — the transcript
//! keeps the whole value.
//!
//! The history is read as a [`HistorySnapshot`] and never copied: a build
//! that trims nothing hands the same snapshot back, and a build that trims
//! shares every message it does not rewrite. [`plan_stale_trim`] is the
//! decision and the new texts; [`trim_stale_results`] applies it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::types::{ContentBlock, Message, ToolResultBlock};
use crate::ports::PortError;
use crate::ports::engine_view::HistorySnapshot;
use crate::runtime::result_eviction::{
    is_compacted_placeholder, is_pinned_result, pins_invalidated_by_writes,
};
use crate::runtime::tool_result_split::{py_head, py_len};
use crate::runtime::untrusted_output::Render;

/// The template of the pointer a trimmed result ends with.
pub const STALE_TRIM_TEMPLATE: &str = "result_stale_trim";

/// The metadata flag a trimmed result block carries.
pub const STALE_TRIMMED_METADATA_KEY: &str = "stale_trimmed";

/// `_calls_of_the_latest_round`: the call ids of the last message carrying
/// tool calls.
pub fn calls_of_the_latest_round(history: &HistorySnapshot) -> HashSet<&str> {
    for index in (0..history.len()).rev() {
        let Some(message) = history.get(index) else {
            continue;
        };
        let ids: HashSet<&str> = message
            .content_blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse(call) => Some(call.tool_call_id.as_str()),
                _ => None,
            })
            .collect();
        if !ids.is_empty() {
            return ids;
        }
    }
    HashSet::new()
}

/// Python's `str.isspace()` for one character: Rust's whitespace and the
/// four separators U+001C..U+001F.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()`.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(py_space)
}

/// Python's line boundaries (`str.splitlines`).
fn is_line_boundary(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{0b}'
            | '\u{0c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Every line of `str.splitlines(keepends=True)`, in order, without a list.
fn for_each_line_keepends<'a>(text: &'a str, mut f: impl FnMut(&'a str)) {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte.is_ascii() {
            index += 1;
            if matches!(byte, b'\n' | b'\r' | 0x0b | 0x0c | 0x1c..=0x1e) {
                if byte == b'\r' && bytes.get(index) == Some(&b'\n') {
                    index += 1;
                }
                f(&text[start..index]);
                start = index;
            }
            continue;
        }
        let c = text[index..].chars().next().unwrap_or('\0');
        index += c.len_utf8();
        if is_line_boundary(c) {
            f(&text[start..index]);
            start = index;
        }
    }
    if start < text.len() {
        f(&text[start..]);
    }
}

/// `str.splitlines(keepends=True)`.
pub fn py_splitlines_keepends(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    for_each_line_keepends(text, |line| lines.push(line));
    lines
}

/// `_protected_prefixes`: the configured prefixes, stripped, empty ones
/// dropped.
pub fn protected_prefixes(raw: &str) -> Vec<&str> {
    raw.split(',')
        .map(py_strip)
        .filter(|part| !part.is_empty())
        .collect()
}

/// `_carried_lines`: lines of the cut part (not wholly inside the head of
/// `head` code points) whose stripped text starts with a prefix.
pub fn carried_lines<'a>(content: &'a str, head: i64, prefixes: &[&str]) -> Vec<&'a str> {
    let mut carried = Vec::new();
    if prefixes.is_empty() {
        return carried;
    }
    if let Some(start) = plain_ascii_start(content, head) {
        // Only `\n` ends a line and a code point is a byte: the lines that
        // end inside the head are skipped without being read.
        for line in content[start..].split_inclusive('\n') {
            let text = py_strip(line);
            if prefixes.iter().any(|prefix| text.starts_with(prefix)) {
                carried.push(text);
            }
        }
        return carried;
    }
    let mut offset: i64 = 0;
    for_each_line_keepends(content, |line| {
        offset += i64::try_from(py_len(line)).unwrap_or(i64::MAX);
        let text = py_strip(line);
        if offset > head && prefixes.iter().any(|prefix| text.starts_with(prefix)) {
            carried.push(text);
        }
    });
    carried
}

/// Whether every byte is ASCII and none is a line boundary other than
/// `\n`. Eight bytes at a time: only a word holding a control byte is
/// looked at byte by byte.
fn plain_ascii(bytes: &[u8]) -> bool {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    const SPACE: u64 = 0x2020_2020_2020_2020;
    let unusual = |b: u8| b >= 0x80 || matches!(b, b'\r' | 0x0b | 0x0c | 0x1c..=0x1e);
    let (words, rest) = bytes.as_chunks::<8>();
    for chunk in words {
        let x = u64::from_le_bytes(*chunk);
        if x & HIGH != 0 {
            return false;
        }
        // A byte below 0x20 sets its high bit in `x - SPACE` (no byte is
        // above 0x7f here, so nothing borrows across bytes wrongly).
        if x.wrapping_sub(SPACE) & !x & HIGH != 0 && chunk.iter().any(|&b| unusual(b)) {
            return false;
        }
    }
    !rest.iter().any(|&b| unusual(b))
}

/// For an ASCII text whose only line boundary is `\n`: the byte where the
/// first line that does not end inside the head (`head` code points)
/// starts. `None` for any other text.
fn plain_ascii_start(content: &str, head: i64) -> Option<usize> {
    let bytes = content.as_bytes();
    if !plain_ascii(bytes) {
        return None;
    }
    let head = usize::try_from(head.max(0)).unwrap_or(usize::MAX);
    if head >= bytes.len() {
        return Some(bytes.len());
    }
    Some(content[..head].rfind('\n').map_or(0, |at| at + 1))
}

fn pointer_context(kept: i64, dropped: i64, fresh_count: i64) -> Map<String, Value> {
    let mut context = Map::new();
    context.insert("kept_chars".into(), Value::from(kept));
    context.insert("dropped_chars".into(), Value::from(dropped));
    context.insert("fresh_count".into(), Value::from(fresh_count));
    context
}

/// `_shortened`: the head, the carried lines and the pointer, joined by
/// newlines.
pub fn shortened(
    content: &str,
    head: i64,
    prefixes: &[&str],
    render: Render<'_>,
    fresh_count: i64,
) -> Result<String, PortError> {
    let carried = carried_lines(content, head, prefixes);
    let total = i64::try_from(py_len(content)).unwrap_or(i64::MAX);
    let carried_chars: i64 = carried
        .iter()
        .map(|line| i64::try_from(py_len(line)).unwrap_or(i64::MAX))
        .sum();
    let kept = (head + carried_chars).min(total);
    let pointer = render(
        STALE_TRIM_TEMPLATE,
        &pointer_context(kept, (total - kept).max(0), fresh_count),
    )?;
    let head_text = py_head(content, head);
    let mut out = String::with_capacity(
        head_text.len() + carried.iter().map(|l| l.len() + 1).sum::<usize>() + pointer.len() + 1,
    );
    out.push_str(head_text);
    for line in carried {
        out.push('\n');
        out.push_str(line);
    }
    out.push('\n');
    out.push_str(&pointer);
    Ok(out)
}

/// `_widest_rest`: an upper bound on what follows the head.
pub fn widest_rest(
    content: &str,
    prefixes: &[&str],
    render: Render<'_>,
    fresh_count: i64,
) -> Result<i64, PortError> {
    let carried = carried_lines(content, 0, prefixes);
    let total = i64::try_from(py_len(content)).unwrap_or(i64::MAX);
    let pointer = render(
        STALE_TRIM_TEMPLATE,
        &pointer_context(total, total, fresh_count),
    )?;
    // len("\n".join(["", *carried, pointer]))
    let mut width = i64::try_from(py_len(&pointer)).unwrap_or(i64::MAX);
    for line in carried {
        width += 1 + i64::try_from(py_len(line)).unwrap_or(i64::MAX);
    }
    Ok(width + 1)
}

/// `len(text) > limit`, without counting a text whose bytes already fit.
fn longer_than(text: &str, limit: i64) -> bool {
    let bytes = i64::try_from(text.len()).unwrap_or(i64::MAX);
    if bytes <= limit {
        return false;
    }
    i64::try_from(py_len(text)).unwrap_or(i64::MAX) > limit
}

/// `_message_chars`: what a message puts into the request, a cut result
/// counted at its head.
pub fn message_chars(message: &Message, sticky: &HashSet<String>, limit: i64) -> i64 {
    let len = |text: &str| i64::try_from(py_len(text)).unwrap_or(i64::MAX);
    let mut total = message.reasoning_content.as_deref().map_or(0, len);
    for block in &message.content_blocks {
        total += match block {
            ContentBlock::ToolResult(result) => {
                let size = len(&result.content);
                if sticky.contains(&result.tool_call_id) {
                    size.min(limit)
                } else {
                    size
                }
            }
            ContentBlock::ToolUse(call) => len(&call.name) + len(&call.arguments_json),
            ContentBlock::Text(text) => len(&text.text),
            ContentBlock::Thinking(thinking) => len(&thinking.text),
            ContentBlock::ImageRef(_) => 0,
        };
    }
    total
}

/// Why the window's share of [`stale_trim_batch_chars`] is no integer:
/// the reference's `int(...)` of the product raises.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BatchCharsError {
    /// `OverflowError: cannot convert float infinity to integer`.
    #[error("cannot convert float infinity to integer")]
    Infinite,
    /// `ValueError: cannot convert float NaN to integer`.
    #[error("cannot convert float NaN to integer")]
    NotANumber,
}

/// `stale_trim_batch_chars(rc)` as the reference computes it: the batch, or
/// the window's share, whichever is larger; a share that is not a finite
/// number fails as `int(...)` does there.
pub fn checked_stale_trim_batch_chars(rc: &LoopConstants) -> Result<i64, BatchCharsError> {
    let by_window = (rc.tool_result_stale_trim_window_share
        * rc.model_context_window.max(0) as f64
        * rc.token_count_chars_per_token_latin)
        .trunc();
    if by_window.is_nan() {
        return Err(BatchCharsError::NotANumber);
    }
    if by_window.is_infinite() {
        return Err(BatchCharsError::Infinite);
    }
    // A finite share past `i64::MAX` is a Python int larger than any batch;
    // saturating keeps the comparison it takes part in.
    Ok(rc.tool_result_stale_trim_batch_chars.max(by_window as i64))
}

/// `stale_trim_batch_chars(rc)`: the batch, or the window's share, whichever
/// is larger. The validation of `LoopConstants` keeps the share finite
/// (`tool_result_stale_trim_window_share` is at most 1, the ratios are
/// finite); a share that is not is taken as no trim at all (`i64::MAX`)
/// here, and [`checked_stale_trim_batch_chars`] is the reference's failure.
pub fn stale_trim_batch_chars(rc: &LoopConstants) -> i64 {
    checked_stale_trim_batch_chars(rc).unwrap_or(i64::MAX)
}

/// One block a build rewrites: where it is and its new text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrimRewrite {
    /// The message's index in the history.
    pub message: usize,
    /// The block's index in the message.
    pub block: usize,
    /// The shortened text.
    pub content: String,
}

/// What one build decided.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrimPlan {
    /// Every block to rewrite, in transcript order. Empty: the view is the
    /// history as it is.
    pub rewrites: Vec<TrimRewrite>,
    /// The sticky set after this build.
    pub sticky: HashSet<String>,
}

/// The decision of `trim_stale_results` and the texts it writes
/// (`stale_result_trim.py:220-351`).
pub fn plan_stale_trim(
    history: &HistorySnapshot,
    rc: &LoopConstants,
    render: Render<'_>,
    pinned_ids: &HashSet<String>,
    already_trimmed: HashSet<String>,
    roles: &ToolRoleMap,
) -> Result<TrimPlan, PortError> {
    let mut sticky = already_trimmed;
    if !rc.tool_result_stale_trim_enabled {
        return Ok(TrimPlan {
            rewrites: Vec::new(),
            sticky,
        });
    }
    let limit = rc.tool_result_stale_max_chars;
    let prefixes = protected_prefixes(&rc.tool_result_stale_trim_protected_prefixes);
    let split_limit = rc
        .tool_result_split_enabled
        .then_some(rc.tool_result_content_max_chars);
    let latest_round = calls_of_the_latest_round(history);

    let results: Vec<&ToolResultBlock> = history
        .iter()
        .flat_map(|message| message.content_blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult(result) if !is_compacted_placeholder(&result.content) => {
                Some(result)
            }
            _ => None,
        })
        .collect();
    let fresh_count = rc.tool_result_fresh_count.max(0);
    let fresh: HashSet<&str> = if fresh_count > 0 {
        // results[len(results) - fresh_count:]
        let start = results
            .len()
            .saturating_sub(usize::try_from(fresh_count).unwrap_or(usize::MAX));
        results[start..]
            .iter()
            .map(|block| block.tool_call_id.as_str())
            .collect()
    } else {
        HashSet::new()
    };

    let mut to_trim: HashSet<String> = HashSet::new();
    let mut candidates: Vec<&str> = Vec::new();
    let mut new_saved: i64 = 0;
    let mut invalidated: Option<HashSet<String>> = None;
    let none = HashSet::new();
    for block in &results {
        if !longer_than(&block.content, limit) {
            continue;
        }
        if is_pinned_result(block, pinned_ids, true, &none) {
            let lifted =
                invalidated.get_or_insert_with(|| pins_invalidated_by_writes(history, roles));
            if is_pinned_result(block, pinned_ids, true, lifted) {
                continue;
            }
        }
        if sticky.contains(&block.tool_call_id) {
            to_trim.insert(block.tool_call_id.clone());
            continue;
        }
        let id = block.tool_call_id.as_str();
        if fresh.contains(id) || latest_round.contains(id) {
            continue;
        }
        let total = i64::try_from(py_len(&block.content)).unwrap_or(i64::MAX);
        let cut = shortened(&block.content, limit, &prefixes, render, fresh_count)?;
        let saved = total - i64::try_from(py_len(&cut)).unwrap_or(i64::MAX);
        if saved <= 0 {
            continue;
        }
        candidates.push(id);
        new_saved += saved;
    }

    if new_saved > stale_trim_batch_chars(rc) {
        let view_chars: i64 = history
            .iter()
            .map(|message| message_chars(message, &sticky, limit))
            .sum();
        if new_saved as f64 >= rc.tool_result_stale_trim_min_share * view_chars as f64 {
            to_trim.extend(candidates.iter().map(|id| (*id).to_string()));
        }
    }
    let present: HashSet<&str> = results
        .iter()
        .map(|block| block.tool_call_id.as_str())
        .collect();
    sticky.retain(|id| present.contains(id.as_str()));
    if to_trim.is_empty() {
        return Ok(TrimPlan {
            rewrites: Vec::new(),
            sticky,
        });
    }

    let mut rewrites = Vec::new();
    for (message_index, message) in history.iter().enumerate() {
        for (block_index, block) in message.content_blocks.iter().enumerate() {
            let ContentBlock::ToolResult(existing) = block else {
                continue;
            };
            if !to_trim.contains(&existing.tool_call_id) {
                continue;
            }
            let mut text = shortened(&existing.content, limit, &prefixes, render, fresh_count)?;
            if let Some(split_limit) = split_limit
                && i64::try_from(py_len(&text)).unwrap_or(i64::MAX) > split_limit
            {
                let widest = widest_rest(&existing.content, &prefixes, render, fresh_count)?;
                let head = (split_limit - widest).max(0);
                text = shortened(&existing.content, head, &prefixes, render, fresh_count)?;
            }
            rewrites.push(TrimRewrite {
                message: message_index,
                block: block_index,
                content: text,
            });
        }
    }
    for id in to_trim {
        if present.contains(id.as_str()) {
            sticky.insert(id);
        }
    }
    Ok(TrimPlan { rewrites, sticky })
}

/// A block's copy with its new text and the `stale_trimmed` flag
/// (`existing.model_copy(update=...)`); the old text is not copied.
pub fn trimmed_block(existing: &ToolResultBlock, content: String) -> ToolResultBlock {
    let mut metadata = existing.metadata.clone();
    metadata.insert(STALE_TRIMMED_METADATA_KEY.into(), Value::Bool(true));
    ToolResultBlock {
        tool_call_id: existing.tool_call_id.clone(),
        content,
        is_error: existing.is_error,
        metadata,
        canonical_ref: existing.canonical_ref.clone(),
        canonical_content: existing.canonical_content.clone(),
        path: existing.path.clone(),
        images: existing.images.clone(),
    }
}

/// `history` with the plan's rewrites applied: every other message shared,
/// and in a rewritten message every other block copied once.
pub fn apply_trim_plan(history: &HistorySnapshot, plan: &TrimPlan) -> HistorySnapshot {
    if plan.rewrites.is_empty() {
        return history.clone();
    }
    let mut by_message: HashMap<usize, Vec<&TrimRewrite>> = HashMap::new();
    for rewrite in &plan.rewrites {
        by_message.entry(rewrite.message).or_default().push(rewrite);
    }
    let mut out = HistorySnapshot::new();
    for index in 0..history.len() {
        let Some(shared) = history.get_shared(index) else {
            continue;
        };
        let Some(rewrites) = by_message.get(&index) else {
            out.push(Arc::clone(shared));
            continue;
        };
        let blocks = shared
            .content_blocks
            .iter()
            .enumerate()
            .map(
                |(at, block)| match (block, rewrites.iter().find(|rewrite| rewrite.block == at)) {
                    (ContentBlock::ToolResult(existing), Some(rewrite)) => {
                        ContentBlock::ToolResult(trimmed_block(existing, rewrite.content.clone()))
                    }
                    _ => block.clone(),
                },
            )
            .collect();
        out.push(Arc::new(Message {
            role: shared.role,
            content_blocks: blocks,
            reasoning_content: shared.reasoning_content.clone(),
            reasoning_items: shared.reasoning_items.clone(),
            created_at: shared.created_at,
            metadata: shared.metadata.clone(),
        }));
    }
    out
}

/// `trim_stale_results(history, rc, prompts, *, pinned_ids=(),
/// already_trimmed=(), roles=EMPTY_TOOL_ROLE_MAP)`: the view and the sticky
/// set after this build.
pub fn trim_stale_results(
    history: &HistorySnapshot,
    rc: &LoopConstants,
    render: Render<'_>,
    pinned_ids: &HashSet<String>,
    already_trimmed: HashSet<String>,
    roles: &ToolRoleMap,
) -> Result<(HistorySnapshot, HashSet<String>), PortError> {
    let plan = plan_stale_trim(history, rc, render, pinned_ids, already_trimmed, roles)?;
    let view = apply_trim_plan(history, &plan);
    Ok((view, plan.sticky))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{MessageRole, ToolUseBlock};
    use crate::runtime::untrusted_output::bundled_render;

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

    fn result(id: &str, content: String) -> Message {
        Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(id, content))],
        )
    }

    #[test]
    fn old_large_results_are_cut_in_one_batch_and_stay_cut() {
        let mut rc = LoopConstants {
            tool_result_stale_trim_enabled: true,
            tool_result_fresh_count: 1,
            tool_result_stale_trim_batch_chars: 1000,
            tool_result_stale_trim_min_share: 0.0,
            ..LoopConstants::default()
        };
        let mut history = HistorySnapshot::new();
        for i in 0..4 {
            let id = format!("c{i}");
            history.push(call(&id));
            history.push(result(&id, format!("Source: s{i}\n{}", "x".repeat(5000))));
        }
        let render: Render<'_> = &bundled_render;
        let (view, sticky) = trim_stale_results(
            &history,
            &rc,
            render,
            &HashSet::new(),
            HashSet::new(),
            &ToolRoleMap::default(),
        )
        .unwrap();
        assert_eq!(sticky.len(), 3);
        assert!(!view.ptr_eq(&history));
        assert!(Arc::ptr_eq(
            view.get_shared(0).unwrap(),
            history.get_shared(0).unwrap()
        ));
        let ContentBlock::ToolResult(cut) = &view[1].content_blocks[0] else {
            panic!("a result")
        };
        assert!(cut.content.len() < 3000);
        assert_eq!(cut.metadata.get("stale_trimmed"), Some(&Value::Bool(true)));
        assert!(Arc::ptr_eq(
            view.get_shared(7).unwrap(),
            history.get_shared(7).unwrap()
        ));
        // Nothing to add: the same snapshot back.
        rc.tool_result_stale_trim_enabled = false;
        let (same, _) = trim_stale_results(
            &history,
            &rc,
            render,
            &HashSet::new(),
            sticky,
            &ToolRoleMap::default(),
        )
        .unwrap();
        assert!(same.ptr_eq(&history));
    }

    /// The reference's rule over every line, for comparison with the
    /// shortcut of `carried_lines`.
    fn carried_slowly<'a>(content: &'a str, head: i64, prefixes: &[&str]) -> Vec<&'a str> {
        let mut offset = 0i64;
        let mut out = Vec::new();
        for line in py_splitlines_keepends(content) {
            offset += py_len(line) as i64;
            let text = py_strip(line);
            if offset > head && prefixes.iter().any(|p| text.starts_with(p)) {
                out.push(text);
            }
        }
        out
    }

    #[test]
    fn the_ascii_shortcut_carries_what_the_reference_carries() {
        let prefixes = ["Source:", "Cite:"];
        let texts = [
            "Source: a\nxx\nCite: b\n".to_string(),
            "head\nSource: a\r\nmore\x0bCite: b".to_string(),
            "\tSource: tabbed \nSource: x".to_string(),
            format!("{}\nSource: late\n", "y".repeat(100)),
            "жж\nSource: ж\n".to_string(),
            "Source: one line, no newline".to_string(),
            String::new(),
        ];
        for text in &texts {
            for head in [-1i64, 0, 1, 5, 9, 10, 11, 50, 101, 102, 1000] {
                assert_eq!(
                    carried_lines(text, head, &prefixes),
                    carried_slowly(text, head, &prefixes),
                    "{text:?} at {head}"
                );
            }
        }
        assert!(plain_ascii(b"abc\ndef\tghi jklmnopqrstu"));
        assert!(!plain_ascii(b"abcdefghij\rk"));
        assert!(!plain_ascii("abcdefghijж".as_bytes()));
        assert!(!plain_ascii(b"abcdefgh\x1d"));
    }

    #[test]
    fn splitlines_and_strip_as_python() {
        assert_eq!(
            py_splitlines_keepends("a\r\nb\rc\n\nd"),
            vec!["a\r\n", "b\r", "c\n", "\n", "d"]
        );
        assert_eq!(py_strip("\u{1c} x \t"), "x");
        assert_eq!(protected_prefixes(" a, ,b,"), vec!["a", "b"]);
    }

    #[test]
    fn a_share_that_is_no_number_fails_as_int_of_it_does() {
        let mut rc = LoopConstants {
            tool_result_stale_trim_batch_chars: 1000,
            tool_result_stale_trim_window_share: 0.5,
            model_context_window: 100,
            ..LoopConstants::default()
        };
        rc.token_count_chars_per_token_latin = 4.0;
        assert_eq!(checked_stale_trim_batch_chars(&rc), Ok(1000));
        rc.token_count_chars_per_token_latin = f64::INFINITY;
        assert_eq!(
            checked_stale_trim_batch_chars(&rc),
            Err(BatchCharsError::Infinite)
        );
        assert_eq!(stale_trim_batch_chars(&rc), i64::MAX);
        rc.token_count_chars_per_token_latin = f64::NAN;
        assert_eq!(
            checked_stale_trim_batch_chars(&rc),
            Err(BatchCharsError::NotANumber)
        );
        rc.token_count_chars_per_token_latin = 1e300;
        assert_eq!(checked_stale_trim_batch_chars(&rc), Ok(i64::MAX));
    }
}
