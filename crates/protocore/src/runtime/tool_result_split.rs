// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_result_split.py @ 0e80b0c.
//!
//! Projecting a tool result down to what the next request can afford: keep
//! the head, say how much was cut, point at where the whole value is. Applied
//! to the request view only; the transcript keeps the canonical value.
//!
//! Lengths and cuts are in code points, as Python's `len` and slicing are.
//! The helpers [`py_len`] and [`py_head`] are shared by the window's modules.

use crate::contracts::runtime_constants::LoopConstants;

/// One result's text as the next request should carry it
/// (`tool_result_split.py:25`, a frozen dataclass).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ResultProjection {
    /// The projected text; the canonical value when nothing was cut.
    pub content: String,
    /// How much of the canonical value this projection leaves out.
    pub dropped_chars: i64,
}

impl ResultProjection {
    /// A projection that cuts nothing.
    pub fn whole(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            dropped_chars: 0,
        }
    }

    /// `is_shortened`: whether anything was cut.
    pub fn is_shortened(&self) -> bool {
        self.dropped_chars > 0
    }
}

/// How a text of a given length is projected: the code points of the head
/// it keeps and the pointer that follows it, or `None` to keep it whole.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SplitPlan {
    /// `content[:limit]`, as a Python slice stop.
    pub head_stop: i64,
    /// `len(content) - limit`.
    pub dropped: i64,
    /// `[truncated N chars; full result at REF]`.
    pub pointer: String,
}

/// The decision of `project_result_content` for a text of `len_chars` code
/// points (`tool_result_split.py:40-58`), without the text.
pub fn split_plan(
    len_chars: i64,
    rc: &LoopConstants,
    canonical_ref: Option<&str>,
) -> Option<SplitPlan> {
    if !rc.tool_result_split_enabled {
        return None;
    }
    let limit = rc.tool_result_content_max_chars;
    if len_chars <= limit {
        return None;
    }
    let dropped = len_chars - limit;
    let pointer = match canonical_ref {
        Some(reference) if !reference.is_empty() => {
            format!("[truncated {dropped} chars; full result at {reference}]")
        }
        _ => format!("[truncated {dropped} chars]"),
    };
    Some(SplitPlan {
        head_stop: limit,
        dropped,
        pointer,
    })
}

/// `project_result_content(content, *, rc, canonical_ref=None)`.
pub fn project_result_content(
    content: &str,
    rc: &LoopConstants,
    canonical_ref: Option<&str>,
) -> ResultProjection {
    let len = i64::try_from(py_len(content)).unwrap_or(i64::MAX);
    match split_plan(len, rc, canonical_ref) {
        None => ResultProjection::whole(content),
        Some(plan) => {
            let head = py_head(content, plan.head_stop);
            let mut projected = String::with_capacity(head.len() + 1 + plan.pointer.len());
            projected.push_str(head);
            projected.push('\n');
            projected.push_str(&plan.pointer);
            ResultProjection {
                content: projected,
                dropped_chars: plan.dropped,
            }
        }
    }
}

/// `len(text)`: code points.
pub fn py_len(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

/// The byte offset of the stop of a Python slice `text[:stop]`.
pub fn py_stop_offset(text: &str, stop: i64) -> usize {
    let stop = if stop < 0 {
        let len = i64::try_from(py_len(text)).unwrap_or(i64::MAX);
        (len + stop).max(0)
    } else {
        stop
    };
    let stop = usize::try_from(stop).unwrap_or(usize::MAX);
    if stop >= text.len() {
        return text.len();
    }
    if text.is_ascii() {
        return stop;
    }
    text.char_indices()
        .nth(stop)
        .map_or(text.len(), |(offset, _)| offset)
}

/// `text[:stop]`, with Python's slice rules (a negative stop counts from
/// the end).
pub fn py_head(text: &str, stop: i64) -> &str {
    &text[..py_stop_offset(text, stop)]
}

/// `text[start:]` for `start >= 0`.
pub fn py_tail_from(text: &str, start: usize) -> &str {
    if start >= text.len() {
        return "";
    }
    if text.is_ascii() {
        return &text[start..];
    }
    match text.char_indices().nth(start) {
        Some((offset, _)) => &text[offset..],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(enabled: bool, max: i64) -> LoopConstants {
        LoopConstants {
            tool_result_split_enabled: enabled,
            tool_result_content_max_chars: max,
            ..LoopConstants::default()
        }
    }

    #[test]
    fn short_or_disabled_is_whole() {
        assert_eq!(
            project_result_content("abc", &rc(true, 3), None),
            ResultProjection::whole("abc")
        );
        assert_eq!(
            project_result_content("abcdef", &rc(false, 3), None),
            ResultProjection::whole("abcdef")
        );
    }

    #[test]
    fn long_is_cut_in_code_points_with_a_pointer() {
        let p = project_result_content("абвгде", &rc(true, 2), Some("blob://x"));
        assert_eq!(
            p.content,
            "аб\n[truncated 4 chars; full result at blob://x]"
        );
        assert_eq!(p.dropped_chars, 4);
        assert!(p.is_shortened());
        let p = project_result_content("abcdef", &rc(true, 4), Some(""));
        assert_eq!(p.content, "abcd\n[truncated 2 chars]");
    }

    #[test]
    fn python_slice_stops() {
        assert_eq!(py_head("abcdef", -2), "abcd");
        assert_eq!(py_head("abc", -9), "");
        assert_eq!(py_head("абв", 2), "аб");
        assert_eq!(py_tail_from("абв", 1), "бв");
        assert_eq!(py_tail_from("абв", 5), "");
    }
}
