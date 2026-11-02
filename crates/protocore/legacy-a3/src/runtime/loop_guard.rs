// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The repeating-stream and identical-tool guard.
//!
//! Two shapes of the same failure: a model that has stopped making progress
//! and is emitting the same passage, or calling the same tool with the same
//! arguments, over and over. Both are measured here as pure functions over
//! text and fingerprints; the turn loop decides what to do about a hit, and
//! every helper is a no-op while the flag is off.

use indexmap::IndexMap;
use serde_json::Value;

use crate::contracts::runtime_constants::RuntimeConstants;
use crate::json_utils::{DumpStyle, dumps};

/// The two things a hit can be about.
pub const KIND_STREAM_REPEAT: &str = "stream_repeat";
pub const KIND_IDENTICAL_TOOL: &str = "identical_tool";

/// One firing of the loop guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopGuardHit {
    pub kind: String,
    pub nudge_index: i64,
    pub stripped_chars: i64,
    pub fingerprint: String,
}

/// Collapse every run of whitespace so two spellings of one passage compare.
pub fn normalize_passage(text: &str) -> String {
    text.split_whitespace().collect::<Vec<&str>>().join(" ")
}

/// The count of characters, which is what the reference means by a length.
fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// Take the first `count` characters, never splitting one in half.
fn take_chars(text: &str, count: usize) -> String {
    text.chars().take(count).collect()
}

/// Cut a repeated tail off `buffer`, returning what is kept and how much went.
///
/// The candidate passage is the last `window_tokens` whitespace-separated
/// tokens; if that passage already stands immediately before itself, the
/// repetition is stripped back to a single copy. The widest window that
/// repeats wins, so a passage repeated three times collapses in one pass
/// rather than needing three. A buffer shorter than `min_chars` is left alone.
pub fn repeating_tail_cut(buffer: &str, min_chars: i64, window_tokens: i64) -> (String, i64) {
    if (char_len(buffer) as i64) < min_chars || window_tokens <= 0 {
        return (buffer.to_string(), 0);
    }
    let tokens: Vec<&str> = buffer.split_whitespace().collect();
    if tokens.len() < 2 {
        return (buffer.to_string(), 0);
    }
    let max_window = std::cmp::min(window_tokens as usize, tokens.len() / 2);
    let mut best_kept: Option<Vec<&str>> = None;
    for width in (1..=max_window).rev() {
        let window = &tokens[tokens.len() - width..];
        let passage = window.join(" ");
        if (char_len(&passage) as i64) < min_chars {
            continue;
        }
        let mut copies = 1;
        let mut end = tokens.len() - width;
        while end >= width && &tokens[end - width..end] == window {
            copies += 1;
            end -= width;
        }
        if copies < 2 {
            continue;
        }
        best_kept = Some(tokens[..end + width].to_vec());
        break;
    }
    let Some(kept_tokens) = best_kept else {
        return (buffer.to_string(), 0);
    };
    let kept = kept_tokens.join(" ");
    let stripped = char_len(buffer) as i64 - char_len(&kept) as i64;
    if stripped <= 0 {
        return (buffer.to_string(), 0);
    }
    (kept, stripped)
}

/// Cut a repeating tail from the visible text, the reasoning, or both.
///
/// Returns the possibly shortened buffers and a hit when either channel was
/// cut. With the flag off the buffers come back untouched.
pub fn inspect_stream_repeat(
    text_buffer: &str,
    reasoning_buffer: &str,
    rc: &RuntimeConstants,
) -> (String, String, Option<LoopGuardHit>) {
    if !rc.loop_guard_enabled {
        return (text_buffer.to_string(), reasoning_buffer.to_string(), None);
    }
    let (new_text, text_stripped) = repeating_tail_cut(
        text_buffer,
        rc.loop_guard_repeat_min_chars,
        rc.loop_guard_repeat_window_tokens,
    );
    let (new_reason, reason_stripped) = repeating_tail_cut(
        reasoning_buffer,
        rc.loop_guard_repeat_min_chars,
        rc.loop_guard_repeat_window_tokens,
    );
    let stripped = text_stripped + reason_stripped;
    if stripped <= 0 {
        return (text_buffer.to_string(), reasoning_buffer.to_string(), None);
    }
    let source = if new_text.is_empty() {
        &new_reason
    } else {
        &new_text
    };
    let fingerprint = take_chars(&normalize_passage(source), 80);
    (
        new_text.clone(),
        new_reason.clone(),
        Some(LoopGuardHit {
            kind: KIND_STREAM_REPEAT.to_string(),
            nudge_index: 0,
            stripped_chars: stripped,
            fingerprint,
        }),
    )
}

/// The stable identity of one tool call, for identical-call detection.
///
/// Arguments arrive either already parsed or as the raw JSON the wire
/// carried, and both have to fingerprint the same, so a string is parsed
/// first and the parse result decides the encoding. A mapping is written with
/// its keys sorted; anything else falls back to the raw text it came as.
pub fn canonical_tool_fingerprint(name: &str, arguments: &Value) -> String {
    let (parsed, raw) = match arguments {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) => (value, text.clone()),
            Err(_) => (Value::String(text.clone()), text.clone()),
        },
        other => (other.clone(), String::new()),
    };
    let payload = match &parsed {
        Value::Object(_) => dumps(&parsed, &DumpStyle::compact().sorted()),
        Value::String(text) => text.clone(),
        other if raw.is_empty() => dumps(other, &DumpStyle::default().sorted()),
        _ => raw,
    };
    format!("{name}:{payload}")
}

/// Whether this fingerprint has already been executed as often as it may be.
pub fn identical_tool_should_block(
    fingerprint: &str,
    prior_counts: &IndexMap<String, i64>,
    rc: &RuntimeConstants,
) -> bool {
    if !rc.loop_guard_enabled {
        return false;
    }
    let seen = prior_counts.get(fingerprint).copied().unwrap_or(0);
    seen >= rc.loop_guard_identical_tool_limit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> RuntimeConstants {
        let mut rc = RuntimeConstants::default();
        rc.loop_guard_enabled = true;
        rc.loop_guard_repeat_min_chars = 10;
        rc.loop_guard_repeat_window_tokens = 8;
        rc.loop_guard_identical_tool_limit = 2;
        rc
    }

    #[test]
    fn a_short_buffer_is_left_alone() {
        let (kept, stripped) = repeating_tail_cut("hi there", 24, 8);
        assert_eq!(kept, "hi there");
        assert_eq!(stripped, 0);
    }

    #[test]
    fn a_repeated_passage_collapses_to_one_copy() {
        let passage = "the same words again ";
        let buffer = passage.repeat(3);
        let (kept, stripped) = repeating_tail_cut(buffer.trim(), 10, 8);
        assert_eq!(kept, "the same words again");
        assert!(stripped > 0);
    }

    #[test]
    fn the_flag_off_returns_both_buffers_untouched() {
        let rc = RuntimeConstants::default();
        let text = "aa bb aa bb aa bb";
        let (kept_text, kept_reason, hit) = inspect_stream_repeat(text, "", &rc);
        assert_eq!(kept_text, text);
        assert_eq!(kept_reason, "");
        assert!(hit.is_none());
    }

    #[test]
    fn a_cut_reports_a_hit_naming_the_passage() {
        let rc = armed();
        let text = "alpha beta gamma ".repeat(2);
        let (kept, _reason, hit) = inspect_stream_repeat(text.trim(), "", &rc);
        let hit = hit.expect("the repeat is cut");
        assert_eq!(hit.kind, KIND_STREAM_REPEAT);
        assert_eq!(kept, "alpha beta gamma");
        assert_eq!(hit.fingerprint, "alpha beta gamma");
        assert!(hit.stripped_chars > 0);
    }

    #[test]
    fn a_reasoning_only_repeat_still_reports_a_hit() {
        let rc = armed();
        let reasoning = "one two three ".repeat(2);
        let (_text, kept, hit) = inspect_stream_repeat("", reasoning.trim(), &rc);
        let hit = hit.expect("the reasoning repeat is cut");
        assert_eq!(kept, "one two three");
        assert_eq!(hit.fingerprint, "one two three");
    }

    #[test]
    fn a_mapping_fingerprints_with_its_keys_sorted() {
        let value = serde_json::json!({"b": 2, "a": 1});
        assert_eq!(
            canonical_tool_fingerprint("Read", &value),
            r#"Read:{"a":1,"b":2}"#
        );
    }

    #[test]
    fn raw_json_text_and_the_parsed_mapping_agree() {
        let text = Value::String(r#"{"b": 2, "a": 1}"#.to_string());
        let parsed = serde_json::json!({"a": 1, "b": 2});
        assert_eq!(
            canonical_tool_fingerprint("Read", &text),
            canonical_tool_fingerprint("Read", &parsed)
        );
    }

    #[test]
    fn unparseable_argument_text_fingerprints_as_itself() {
        let text = Value::String("not json".to_string());
        assert_eq!(canonical_tool_fingerprint("Bash", &text), "Bash:not json");
    }

    #[test]
    fn a_number_in_argument_text_keeps_the_text_it_arrived_as() {
        let text = Value::String("123".to_string());
        assert_eq!(canonical_tool_fingerprint("Bash", &text), "Bash:123");
    }

    #[test]
    fn the_limit_blocks_only_once_it_is_reached() {
        let rc = armed();
        let mut counts: IndexMap<String, i64> = IndexMap::new();
        counts.insert("Read:{}".to_string(), 1_i64);
        assert!(!identical_tool_should_block("Read:{}", &counts, &rc));
        counts.insert("Read:{}".to_string(), 2_i64);
        assert!(identical_tool_should_block("Read:{}", &counts, &rc));
    }

    #[test]
    fn the_flag_off_never_blocks() {
        let rc = RuntimeConstants::default();
        let mut counts: IndexMap<String, i64> = IndexMap::new();
        counts.insert("Read:{}".to_string(), 99_i64);
        assert!(!identical_tool_should_block("Read:{}", &counts, &rc));
    }
}
