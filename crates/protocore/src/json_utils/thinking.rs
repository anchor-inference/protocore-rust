// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The reference's regular expressions, as Python's `re` matches them.
//!
//! The patterns are case-insensitive `str` patterns, and Python folds case
//! with its own tables: `i` also matches `İ` (U+0130) and `ı` (U+0131), `k`
//! matches the Kelvin sign, `s` matches `ſ`. `\s` is `str.isspace()`, which
//! counts U+001C-U+001F. The patterns below spell those classes out instead
//! of relying on another engine's folding, and run over the generalised
//! UTF-8 of [`super::pystr`], where `(?s-u:.)` steps over a lone surrogate
//! as Python's `[\s\S]` does.
//!
//! The prefix pattern ends in a lookahead, which the `regex` engine has not;
//! [`strip_thinking_process_prefix`] decides it by hand, with the same
//! result.

use std::sync::LazyLock;

use regex::bytes::Regex;

use super::pystr::{PyStr, decode_at, is_py_space};

/// The reference's patterns, as written in its source (for the module's
/// published `re.Pattern` objects).
pub const THINK_TAG_PATTERN: &str = r"<think(?:ing)?>[\s\S]*?</think(?:ing)?>";
/// An opening think tag with no closing one: everything from it to the end is reasoning.
pub const THINK_TAG_UNCLOSED_PATTERN: &str = r"<think(?:ing)?>[\s\S]*$";
/// A `Thinking Process:` paragraph before the JSON a model was asked for.
pub const THINKING_PROCESS_PREFIX_PATTERN: &str = r"^\s*Thinking Process:[\s\S]*?\n\s*\n(?=[\[{])";
/// A fenced code block of JSON (or JavaScript); the first group is its body.
pub const JSON_FENCE_PATTERN: &str = r"```(?:json|javascript|js)?\s*([\s\S]*?)```";

/// Python's `\s` (and `str.isspace()`).
const PY_SPACE_CLASS: &str = r"[\t\n\x0B\x0C\r\x1C-\x1F \x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}]";
/// Any one byte: with the bytes of generalised UTF-8, a lazy or greedy run
/// of these covers whole characters wherever it stops at an ASCII byte.
const ANY: &str = r"(?s-u:.)";

/// The class matching letter `c` in a case-insensitive Python pattern.
fn letter(c: char) -> String {
    match c.to_ascii_lowercase() {
        'i' => "[iI\u{130}\u{131}]".to_string(),
        'k' => "[kK\u{212A}]".to_string(),
        's' => "[sS\u{17F}]".to_string(),
        lower if lower.is_ascii_alphabetic() => {
            format!("[{lower}{}]", lower.to_ascii_uppercase())
        }
        other => regex::escape(&other.to_string()),
    }
}

fn word(text: &str) -> String {
    text.chars().map(letter).collect()
}

fn think_open() -> String {
    format!("<{}(?:{})?>", word("think"), word("ing"))
}

fn think_close() -> String {
    format!("</{}(?:{})?>", word("think"), word("ing"))
}

static THINK_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("{}{ANY}*?{}", think_open(), think_close())).expect("valid pattern")
});

static THINK_TAG_UNCLOSED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("{}{ANY}*$", think_open())).expect("valid pattern"));

static JSON_FENCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        "```(?:{}|{}|{})?{PY_SPACE_CLASS}*({ANY}*?)```",
        word("json"),
        word("javascript"),
        word("js")
    ))
    .expect("valid pattern")
});

/// The letters of `Thinking Process:`, each matched case-insensitively.
const THINKING_PROCESS: &str = "Thinking Process:";

/// Whether code point `cp` matches character `c` of a case-insensitive
/// Python pattern.
fn matches_letter(cp: u32, c: char) -> bool {
    let Some(ch) = char::from_u32(cp) else {
        return false;
    };
    match c.to_ascii_lowercase() {
        'i' => matches!(ch, 'i' | 'I' | '\u{130}' | '\u{131}'),
        'k' => matches!(ch, 'k' | 'K' | '\u{212A}'),
        's' => matches!(ch, 's' | 'S' | '\u{17F}'),
        lower if lower.is_ascii_alphabetic() => ch.to_ascii_lowercase() == lower && ch.is_ascii(),
        other => ch == other,
    }
}

/// `_THINKING_PROCESS_PREFIX_RE.sub("", text)`.
///
/// After `^\s*Thinking Process:`, the lazy run stops at the first newline
/// `k` for which the space run that follows it ends, at `w`, with a newline
/// right before a `[` or `{`: `\s*` takes the whole run, gives back its last
/// character as the second `\n`, and the lookahead sees what follows the
/// run. The match is `[0, w)`.
pub fn strip_thinking_process_prefix(text: &[u8]) -> &[u8] {
    let mut index = 0;
    while index < text.len() {
        let (cp, len) = decode_at(text, index);
        if !is_py_space(cp) {
            break;
        }
        index += len;
    }
    for c in THINKING_PROCESS.chars() {
        if index >= text.len() {
            return text;
        }
        let (cp, len) = decode_at(text, index);
        if !matches_letter(cp, c) {
            return text;
        }
        index += len;
    }
    let mut k = index;
    while k < text.len() {
        if text[k] != b'\n' {
            k += 1;
            continue;
        }
        // The space run after this newline.
        let mut w = k + 1;
        let mut last = None;
        while w < text.len() {
            let (cp, len) = decode_at(text, w);
            if !is_py_space(cp) {
                break;
            }
            last = Some(cp);
            w += len;
        }
        if last == Some(u32::from(b'\n')) && matches!(text.get(w), Some(b'[' | b'{')) {
            return &text[w..];
        }
        // Every later newline of the same run ends at the same `w`.
        k = w.max(k + 1);
    }
    text
}

/// `strip_thinking`: remove `<thinking>` / `<think>` spans, an unclosed one
/// running to the end, and a `Thinking Process:` preamble.
pub fn strip_thinking(text: &PyStr) -> PyStr {
    let closed = THINK_TAG_RE.replace_all(text.as_bytes(), &b""[..]);
    let unclosed = THINK_TAG_UNCLOSED_RE.replace_all(&closed, &b""[..]);
    PyStr::from_bytes_unchecked(strip_thinking_process_prefix(&unclosed).to_vec())
}

/// `[m.group(1) for m in _JSON_FENCE_RE.finditer(text)]`, as byte ranges.
pub fn json_fences(text: &[u8]) -> Vec<std::ops::Range<usize>> {
    JSON_FENCE_RE
        .captures_iter(text)
        .filter_map(|captures| captures.get(1).map(|group| group.range()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(text: &str) -> String {
        strip_thinking(&PyStr::from(text)).to_string()
    }

    #[test]
    fn tags_and_preambles_go() {
        assert_eq!(
            strip("before <thinking>hidden</thinking> after"),
            "before  after"
        );
        assert_eq!(strip("<think>foo</think>bar"), "bar");
        assert_eq!(strip("<THINK>a</think>b<think>c</ThInKiNg>d"), "bd");
        assert_eq!(strip("<think>reasoning never closed {\"a\""), "");
        assert_eq!(
            strip("Thinking Process:\nstep 1\nstep 2\n\n{\"a\": 1}"),
            "{\"a\": 1}"
        );
        assert_eq!(
            strip("  thinking process: x\n \n\n [1]"),
            "  thinking process: x\n \n\n [1]"
        );
        assert_eq!(strip("THINKING PROCESS:\n\n\n[1]"), "[1]");
    }

    #[test]
    fn python_case_folding_is_followed() {
        assert_eq!(strip("<th\u{130}nk>x</th\u{131}nK>y"), "y");
        assert_eq!(strip("<thin\u{212A}>x"), "");
        assert_eq!(strip("Thinking Proce\u{17F}s:\n\n{}"), "{}");
    }

    #[test]
    fn a_lone_surrogate_inside_a_tag_is_stepped_over() {
        let mut text = PyStr::from("<think>a");
        text.push(0xD800);
        text.push_str("</think>z");
        assert_eq!(strip_thinking(&text).as_str(), Some("z"));
    }

    #[test]
    fn fences_are_found_in_order() {
        let text = b"x ```json\n{\"a\": 1}\n``` y ```{}``` ```JS [1]```";
        let groups: Vec<_> = json_fences(text)
            .into_iter()
            .map(|range| String::from_utf8_lossy(&text[range]).into_owned())
            .collect();
        assert_eq!(groups, vec!["{\"a\": 1}\n", "{}", "[1]"]);
    }
}
