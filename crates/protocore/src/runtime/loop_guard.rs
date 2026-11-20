// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/loop_guard.py @ 0e80b0c.
//!
//! Repeating-stream and identical-tool loop guard. Pure functions over stream
//! text and tool fingerprints. The query loop calls these; when the RC flag is
//! off the helpers are no-ops.

use std::collections::BTreeMap;

use crate::contracts::runtime_constants::LoopConstants;
use crate::json_utils::encode::{DumpOptions, EncodeError, dumps};
use crate::json_utils::pystr::{PyStr, is_py_space};
use crate::json_utils::{Value, loads};

/// `GuardKind = Literal["stream_repeat", "identical_tool"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GuardKind {
    /// The model's stream repeats itself.
    StreamRepeat,
    /// The model repeats an identical tool call.
    IdenticalTool,
}

impl GuardKind {
    /// The kind as the reference spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamRepeat => "stream_repeat",
            Self::IdenticalTool => "identical_tool",
        }
    }
}

/// One firing of the loop guard.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LoopGuardHit {
    /// Which guard fired.
    pub kind: GuardKind,
    /// Which nudge of the run it is (from 0).
    pub nudge_index: i64,
    /// How many repeated characters were stripped.
    pub stripped_chars: i64,
    /// The fingerprint of what repeated.
    pub fingerprint: String,
}

/// `str.split()`: the runs of non-white-space code points.
fn py_split(text: &str) -> Vec<&str> {
    text.split(|c: char| is_py_space(u32::from(c)))
        .filter(|word| !word.is_empty())
        .collect()
}

/// `" ".join(text.split())`.
pub fn normalize_passage(text: &str) -> String {
    py_split(text).join(" ")
}

/// `len(text)` in code points.
fn py_len(text: &str) -> usize {
    text.chars().count()
}

/// Return `(kept, stripped_chars)` if `buffer` ends in a repeated passage.
///
/// The detector looks at the last `window_tokens` whitespace-separated
/// tokens as a candidate passage. If that passage already appears earlier in
/// the buffer (at least once, consecutively at the end), the repeated tail is
/// stripped. Short buffers below `min_chars` are left intact.
pub fn repeating_tail_cut(buffer: &str, min_chars: i64, window_tokens: i64) -> (String, i64) {
    if (py_len(buffer) as i64) < min_chars || window_tokens <= 0 {
        return (buffer.to_owned(), 0);
    }
    let tokens = py_split(buffer);
    if tokens.len() < 2 {
        return (buffer.to_owned(), 0);
    }
    let max_window = (window_tokens as usize).min(tokens.len() / 2);
    let mut best_kept: Option<&[&str]> = None;
    for width in (1..=max_window).rev() {
        let window = &tokens[tokens.len() - width..];
        let passage = window.join(" ");
        if (py_len(&passage) as i64) < min_chars {
            continue;
        }
        let mut copies = 1;
        let mut end = tokens.len() - width;
        while end >= width && tokens[end - width..end] == *window {
            copies += 1;
            end -= width;
        }
        if copies < 2 {
            continue;
        }
        best_kept = Some(&tokens[..end + width]);
        break;
    }
    let Some(best_kept) = best_kept else {
        return (buffer.to_owned(), 0);
    };
    let kept = best_kept.join(" ");
    let stripped = py_len(buffer) as i64 - py_len(&kept) as i64;
    if stripped <= 0 {
        return (buffer.to_owned(), 0);
    }
    (kept, stripped)
}

/// Cut a repeating tail from text and/or thinking.
///
/// Returns the (possibly shortened) buffers and a hit if either channel was
/// cut. When the flag is off the buffers are returned unchanged.
pub fn inspect_stream_repeat(
    text_buffer: &str,
    reasoning_buffer: &str,
    rc: &LoopConstants,
) -> (String, String, Option<LoopGuardHit>) {
    if !rc.loop_guard_enabled {
        return (text_buffer.to_owned(), reasoning_buffer.to_owned(), None);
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
        return (text_buffer.to_owned(), reasoning_buffer.to_owned(), None);
    }
    let chosen = if new_text.is_empty() {
        &new_reason
    } else {
        &new_text
    };
    let fingerprint: String = normalize_passage(chosen).chars().take(80).collect();
    let hit = LoopGuardHit {
        kind: GuardKind::StreamRepeat,
        nudge_index: 0,
        stripped_chars: stripped,
        fingerprint,
    };
    (new_text, new_reason, Some(hit))
}

/// The `arguments` of a call as the fingerprint reads them: a string (which
/// may hold JSON) or an already-parsed value.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum FingerprintArguments {
    /// The arguments as text.
    Str(PyStr),
    /// The arguments already parsed.
    Value(Value),
}

impl FingerprintArguments {
    /// The arguments of a [`crate::contracts::types::ToolCall`].
    pub fn from_map(arguments: &serde_json::Map<String, serde_json::Value>) -> Self {
        Self::Value(Value::from_serde(&serde_json::Value::Object(
            arguments.clone(),
        )))
    }
}

/// Stable fingerprint for identical-tool detection.
pub fn canonical_tool_fingerprint(
    name: &str,
    arguments: &FingerprintArguments,
) -> Result<String, EncodeError> {
    let (parsed, raw): (Value, PyStr) = match arguments {
        FingerprintArguments::Str(text) => match loads(text) {
            Ok(parsed) => (parsed, text.clone()),
            // `except (TypeError, ValueError)`: not JSON, so the text itself.
            Err(_) => (Value::Str(text.clone()), text.clone()),
        },
        FingerprintArguments::Value(value) => (value.clone(), PyStr::new()),
    };
    let payload = match &parsed {
        Value::Dict(_) => dumps(
            &parsed,
            DumpOptions {
                sort_keys: true,
                separators: Some((",", ":")),
                ..DumpOptions::default()
            },
        )?
        .to_owned(),
        Value::Str(text) => text.to_string_lossy().into_owned(),
        _ if !raw.is_empty() => raw.to_string_lossy().into_owned(),
        _ => dumps(
            &parsed,
            DumpOptions {
                sort_keys: true,
                ..DumpOptions::default()
            },
        )?,
    };
    Ok(format!("{name}:{payload}"))
}

/// Return true when this fingerprint has already hit the execute limit.
pub fn identical_tool_should_block(
    fingerprint: &str,
    prior_counts: &BTreeMap<String, i64>,
    rc: &LoopConstants,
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
    use serde_json::json;

    fn rc(enabled: bool) -> LoopConstants {
        LoopConstants {
            loop_guard_enabled: enabled,
            ..LoopConstants::default()
        }
    }

    fn text(s: &str) -> FingerprintArguments {
        FingerprintArguments::Str(PyStr::from(s))
    }

    fn value(v: serde_json::Value) -> FingerprintArguments {
        FingerprintArguments::Value(Value::from_serde(&v))
    }

    fn fp(name: &str, args: &FingerprintArguments) -> String {
        canonical_tool_fingerprint(name, args).unwrap()
    }

    #[test]
    fn a_buffer_below_min_chars_is_left_intact() {
        assert_eq!(
            repeating_tail_cut("a b a b", 24, 8),
            ("a b a b".to_owned(), 0)
        );
    }

    #[test]
    fn a_non_positive_window_leaves_the_buffer_intact() {
        let b = "one two three one two three one two three";
        assert_eq!(repeating_tail_cut(b, 1, 0), (b.to_owned(), 0));
        assert_eq!(repeating_tail_cut(b, 1, -3), (b.to_owned(), 0));
    }

    #[test]
    fn fewer_than_two_tokens_is_left_intact() {
        let b = "x".repeat(40);
        assert_eq!(repeating_tail_cut(&b, 1, 8), (b.clone(), 0));
        assert_eq!(repeating_tail_cut("", 0, 8), (String::new(), 0));
    }

    #[test]
    fn a_repeated_tail_is_cut_to_the_first_copy() {
        let b =
            "intro the quick brown fox jumps the quick brown fox jumps the quick brown fox jumps";
        let (kept, stripped) = repeating_tail_cut(b, 10, 8);
        assert_eq!(kept, "intro the quick brown fox jumps");
        assert_eq!(stripped, (py_len(b) - py_len(&kept)) as i64);
    }

    #[test]
    fn the_widest_repeating_window_wins() {
        // "a b a b a b": width 2 repeats three times; width 1 ("b") would not
        // be consecutive at the end beyond one copy.
        let b = "start alpha beta alpha beta alpha beta";
        let (kept, _) = repeating_tail_cut(b, 4, 8);
        assert_eq!(kept, "start alpha beta");
    }

    #[test]
    fn a_window_whose_passage_is_shorter_than_min_chars_is_skipped() {
        // Width 1 passage "ab" is below min_chars 5; width 2 "ab ab" is not a
        // repeat of itself at the end ("ab ab ab ab" tokens: width 2 repeats).
        let b = "ab ab ab ab";
        let (kept, stripped) = repeating_tail_cut(b, 5, 8);
        assert_eq!(kept, "ab ab");
        assert_eq!(stripped, 6);
    }

    #[test]
    fn a_non_consecutive_repeat_is_not_cut() {
        let b = "the quick brown fox then something else the quick brown fox";
        assert_eq!(repeating_tail_cut(b, 4, 8), (b.to_owned(), 0));
    }

    #[test]
    fn the_window_is_capped_by_the_token_window_and_half_the_tokens() {
        let b = "w1 w2 w3 w4 w1 w2 w3 w4";
        // Half of 8 tokens is 4, but the window cap 2 makes width 4 unreachable.
        assert_eq!(repeating_tail_cut(b, 4, 2), (b.to_owned(), 0));
        assert_eq!(repeating_tail_cut(b, 4, 4).0, "w1 w2 w3 w4");
    }

    #[test]
    fn white_space_is_normalised_in_the_kept_text() {
        let b = "go\n\tgo   go   go";
        // The pin answers ('go go', 11).
        let (kept, stripped) = repeating_tail_cut(b, 2, 4);
        assert_eq!(kept, "go go");
        assert_eq!(stripped, 11);
    }

    #[test]
    fn unicode_white_space_splits_like_str_split() {
        // U+00A0 and U+2003 are white space to str.split(); U+200B is not.
        let b = "aa\u{a0}bb\u{2003}aa\u{a0}bb";
        assert_eq!(repeating_tail_cut(b, 2, 4).0, "aa bb");
        let z = "aa\u{200b}bb aa\u{200b}bb";
        assert_eq!(repeating_tail_cut(z, 2, 4).0, "aa\u{200b}bb");
    }

    #[test]
    fn inspect_is_a_no_op_while_the_flag_is_off() {
        let (t, r, hit) = inspect_stream_repeat("ab ab ab ab", "cd cd cd cd", &rc(false));
        assert_eq!(
            (t.as_str(), r.as_str(), hit),
            ("ab ab ab ab", "cd cd cd cd", None)
        );
    }

    #[test]
    fn inspect_without_a_repeat_returns_the_buffers_unchanged() {
        let (t, r, hit) = inspect_stream_repeat("one two three", "four five", &rc(true));
        assert_eq!(
            (t.as_str(), r.as_str(), hit),
            ("one two three", "four five", None)
        );
    }

    #[test]
    fn inspect_cuts_the_text_and_reports_a_hit_with_the_text_fingerprint() {
        let text_buf = "this is a repeated passage of words this is a repeated passage of words this is a repeated passage of words";
        let (t, r, hit) = inspect_stream_repeat(text_buf, "plain", &rc(true));
        assert_eq!(t, "this is a repeated passage of words");
        assert_eq!(r, "plain");
        let hit = hit.unwrap();
        assert_eq!(hit.kind, GuardKind::StreamRepeat);
        assert_eq!(hit.kind.as_str(), "stream_repeat");
        assert_eq!(hit.nudge_index, 0);
        assert_eq!(hit.fingerprint, "this is a repeated passage of words");
        assert_eq!(hit.stripped_chars, (py_len(text_buf) - py_len(&t)) as i64);
    }

    #[test]
    fn inspect_falls_back_to_the_reasoning_fingerprint_when_the_text_is_empty() {
        // Nine "think" tokens: the widest window (4) is 23 chars, below the
        // default minimum 24, so the pin leaves the buffer as it is.
        let reasoning = "think think think think think think think think think ";
        let (t, r, hit) = inspect_stream_repeat("", reasoning, &rc(true));
        assert_eq!((t.as_str(), r.as_str(), hit), ("", reasoning, None));
        let long = "reasoning about the plan reasoning about the plan reasoning about the plan";
        let (_, r, hit) = inspect_stream_repeat("", long, &rc(true));
        assert_eq!(r, "reasoning about the plan");
        assert_eq!(hit.unwrap().fingerprint, "reasoning about the plan");
    }

    #[test]
    fn inspect_adds_both_channels_and_the_fingerprint_is_cut_at_80_code_points() {
        let words: String = (0..30).map(|i| format!("wordnumber{i} ")).collect();
        let block = words.trim().to_owned();
        let doubled = format!("{block} {block}");
        let (t, r, hit) = inspect_stream_repeat(&doubled, &doubled, &rc(true));
        assert_eq!(t, block);
        assert_eq!(r, block);
        let hit = hit.unwrap();
        assert_eq!(hit.fingerprint.chars().count(), 80);
        assert_eq!(
            hit.stripped_chars,
            2 * (py_len(&doubled) - py_len(&block)) as i64
        );
    }

    #[test]
    fn the_fingerprint_of_a_json_object_string_is_sorted_and_compact() {
        assert_eq!(
            fp("Read", &text(r#"{"b": 1, "a": [1, 2]}"#)),
            r#"Read:{"a":[1,2],"b":1}"#
        );
    }

    #[test]
    fn the_fingerprint_of_a_dict_equals_that_of_its_json_text() {
        let from_dict = fp("t", &value(json!({"z": "é", "a": null})));
        assert_eq!(from_dict, r#"t:{"a":null,"z":"\u00e9"}"#);
        assert_eq!(from_dict, fp("t", &text(r#"{"z": "é", "a": null}"#)));
    }

    #[test]
    fn a_string_that_is_not_json_is_its_own_payload() {
        assert_eq!(fp("t", &text("ls -la")), "t:ls -la");
        assert_eq!(fp("t", &text("")), "t:");
    }

    #[test]
    fn a_json_string_literal_is_its_decoded_payload() {
        assert_eq!(fp("t", &text("\"abc\"")), "t:abc");
    }

    #[test]
    fn a_non_object_json_string_keeps_the_raw_text() {
        assert_eq!(fp("t", &text("[1,  2]")), "t:[1,  2]");
        assert_eq!(fp("t", &text("5")), "t:5");
        assert_eq!(fp("t", &text("null")), "t:null");
    }

    #[test]
    fn a_non_object_value_is_dumped_with_sorted_keys() {
        assert_eq!(
            fp("t", &value(json!([1, {"b": 2, "a": 1}]))),
            r#"t:[1, {"a": 1, "b": 2}]"#
        );
        assert_eq!(fp("t", &value(json!(7))), "t:7");
        assert_eq!(fp("t", &value(json!(null))), "t:null");
    }

    #[test]
    fn a_string_value_is_its_own_payload() {
        assert_eq!(fp("t", &value(json!("plain"))), "t:plain");
    }

    #[test]
    fn from_map_reads_a_tool_call_arguments_object() {
        let map = json!({"b": 1, "a": 2}).as_object().unwrap().clone();
        assert_eq!(
            fp("t", &FingerprintArguments::from_map(&map)),
            r#"t:{"a":2,"b":1}"#
        );
    }

    #[test]
    fn identical_tool_blocks_at_the_limit_only_when_enabled() {
        let mut counts = BTreeMap::new();
        counts.insert("t:{}".to_owned(), 3);
        assert!(identical_tool_should_block("t:{}", &counts, &rc(true)));
        assert!(!identical_tool_should_block("t:{}", &counts, &rc(false)));
        counts.insert("t:{}".to_owned(), 2);
        assert!(!identical_tool_should_block("t:{}", &counts, &rc(true)));
        assert!(!identical_tool_should_block("other", &counts, &rc(true)));
    }

    #[test]
    fn identical_tool_follows_the_configured_limit() {
        let mut counts = BTreeMap::new();
        counts.insert("x".to_owned(), 1);
        let rc = LoopConstants {
            loop_guard_enabled: true,
            loop_guard_identical_tool_limit: 1,
            ..LoopConstants::default()
        };
        assert!(identical_tool_should_block("x", &counts, &rc));
    }
}
