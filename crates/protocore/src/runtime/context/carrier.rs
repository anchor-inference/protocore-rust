// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/carrier.py @ 5e0f073.
//!
//! The compaction carrier: a summary is plain text under five fixed
//! headings, requested with `complete_text` and read tolerantly - headed
//! text, text without headings, a JSON envelope, a reply cut at the output
//! cap all become the same shape, each section clamped to its own budget at
//! line boundaries. The instruction is the system message; any sentence of
//! it echoed into the reply is removed.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::contracts::runtime_constants::LoopConstants;
use crate::json_utils::loads_lenient;
use crate::prompts::env::py_isspace;
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::wire_format::py_strip;

/// The five sections in the order they are written, with each one's share of
/// the budget (`SECTIONS`).
pub const SECTIONS: [(&str, f64); 5] = [
    ("Progress", 0.25),
    ("Facts and values", 0.35),
    ("Decisions and constraints", 0.15),
    ("Failures", 0.10),
    ("Open", 0.15),
];

/// Where text under no recognised heading is kept (`NOTES_SECTION`).
pub const NOTES_SECTION: &str = "Notes";

/// The share of the notes section beside other sections.
const NOTES_SHARE_BESIDE_OTHERS: f64 = 0.2;
/// The share of the notes section alone.
const NOTES_SHARE_ALONE: f64 = 1.0;
/// The smallest output cap a summary request carries (`request_max_tokens`).
const MIN_REQUEST_MAX_TOKENS: i64 = 64;
/// The smallest budget the sections share (`read_carrier`).
const MIN_SECTION_BUDGET: i64 = 16;
/// A section cut with no more than this left gets no partial line.
const MIN_PARTIAL_LINE_BUDGET: i64 = 8;
/// How many characters `_unescape_json_fragment` tries cutting off.
const FRAGMENT_CUTS: usize = 8;
/// The shortest instruction sentence recognised when echoed.
pub const MIN_ECHO_SENTENCE_CHARS: usize = 30;

/// Python's `\s` inside a character class.
const WS: &str = r"\s\x1c-\x1f";

/// `re.escape(text)`: a backslash before each character Python's `re`
/// treats as special.
pub fn py_re_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("\\\t"),
            '\n' => out.push_str("\\\n"),
            '\r' => out.push_str("\\\r"),
            '\x0b' => out.push_str("\\\x0b"),
            '\x0c' => out.push_str("\\\x0c"),
            '(' | ')' | '[' | ']' | '{' | '}' | '?' | '*' | '+' | '-' | '|' | '^' | '$' | '\\'
            | '.' | '&' | '~' | '#' | ' ' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// The heading names as one alternation in Python's dialect, each word
/// escaped and `and` also spelt `&` (`_heading_alternation`).
pub fn heading_alternation() -> String {
    SECTIONS
        .iter()
        .map(|(name, _)| {
            name.split(' ')
                .map(|word| {
                    if word == "and" {
                        "(?:and|&)".to_string()
                    } else {
                        py_re_escape(word)
                    }
                })
                .collect::<Vec<_>>()
                .join(r"\s+")
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// `_HEADING_RE`'s pattern in Python's dialect (compiled `re.IGNORECASE`).
pub fn heading_pattern() -> String {
    format!(
        r"^\s*(?:#{{1,6}}\s*)?(?:\*\*|__)?\s*(?P<name>{})\s*(?:\*\*|__)?\s*(?:[:\u2014-]\s*(?:\*\*|__)?\s*(?P<rest>.*))?$",
        heading_alternation()
    )
}

/// `_THINK_RE`'s pattern in Python's dialect (`re.DOTALL | re.IGNORECASE`).
pub const THINK_PATTERN: &str = r"<think>.*?</think>";
/// `_FENCE_RE`'s pattern in Python's dialect.
pub const FENCE_PATTERN: &str = r"^\s*```[a-zA-Z]*\s*$";
/// `_SUMMARY_KEY_RE`'s pattern in Python's dialect (`re.DOTALL`).
pub const SUMMARY_KEY_PATTERN: &str = r#"^\s*\{\s*"summary"\s*:\s*""#;

/// A summary as it will be committed, and how it got that way (`Carrier`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Carrier {
    /// The headed text, clamped to its budget. Empty means nothing usable.
    pub text: String,
    /// Its size, in tokens.
    pub tokens: i64,
    /// The sections that ended up with content, in order.
    pub sections: Vec<String>,
    /// Whether the reply carried at least one recognised heading.
    pub headed: bool,
    /// Whether any section was cut to fit its budget.
    pub clamped: bool,
    /// `"json"`, `"unterminated_json"`, `"truncated"` or empty.
    pub recovered: String,
    /// Lines removed because they repeated the summariser's own instruction.
    pub echoed_lines: i64,
}

/// Tokens a summary of `before_tokens` may spend (`summary_output_budget`).
pub fn summary_output_budget(before_tokens: i64, rc: &LoopConstants, ceiling: i64) -> i64 {
    let scaled = (before_tokens as f64 * rc.compaction_summary_ratio) as i64;
    let floor = rc.compaction_summary_min_output_tokens.min(ceiling);
    1.max(ceiling.min(floor.max(scaled)))
}

/// The output cap put on the wire for a summary budgeted at `budget_tokens`
/// (`request_max_tokens`): twice the budget.
pub fn request_max_tokens(budget_tokens: i64) -> i64 {
    MIN_REQUEST_MAX_TOKENS.max(budget_tokens * 2)
}

fn heading_re() -> &'static crate::runtime::text_analysis::pyre::Regex {
    static RE: OnceLock<crate::runtime::text_analysis::pyre::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let names: Vec<String> = SECTIONS
            .iter()
            .map(|(name, _)| {
                name.split(' ')
                    .map(|word| {
                        if word == "and" {
                            "(?:and|&)".to_string()
                        } else {
                            regex::escape(word)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(&format!("[{WS}]+"))
            })
            .collect();
        let s = format!("[{WS}]");
        crate::runtime::text_analysis::pyre::compile(&format!(
            r"(?i)^{s}*(?:#{{1,6}}{s}*)?(?:\*\*|__)?{s}*(?P<name>{}){s}*(?:\*\*|__)?{s}*(?:[:\x{{2014}}-]{s}*(?:\*\*|__)?{s}*(?P<rest>.*))?$",
            names.join("|")
        ), false)
        .expect("the heading pattern compiles")
    })
}

fn think_re() -> &'static crate::runtime::text_analysis::pyre::Regex {
    static RE: OnceLock<crate::runtime::text_analysis::pyre::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        crate::runtime::text_analysis::pyre::compile(r"(?si)<think>.*?</think>", false)
            .expect("compiles")
    })
}

fn fence_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(&format!(r"^[{WS}]*```[a-zA-Z]*[{WS}]*$")).expect("compiles"))
}

fn summary_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(&format!(
            r#"(?s)^[{WS}]*\{{[{WS}]*"summary"[{WS}]*:[{WS}]*""#
        ))
        .expect("compiles")
    })
}

/// The section a heading spells, whatever its case, spacing or `&`
/// (`_canonical_heading`).
pub fn canonical_heading(found: &str) -> Option<&'static str> {
    let key = py_split_join(&found.to_lowercase().replace('&', "and"));
    SECTIONS
        .iter()
        .find(|(name, _)| name.to_lowercase() == key)
        .map(|(name, _)| *name)
}

/// `" ".join(text.split())`.
pub(crate) fn py_split_join(text: &str) -> String {
    text.split(py_isspace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The first `n` code points of `text`.
pub(crate) fn char_prefix(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// `text[n:]` in code points.
pub(crate) fn char_suffix_from(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((index, _)) => &text[index..],
        None => "",
    }
}

/// The code-point index in `text` of a byte index in `text.lower()`.
fn lowered_index_to_chars(lowered: &str, byte_index: usize) -> usize {
    lowered[..byte_index].chars().count()
}

/// The reply without its reasoning blocks (`_strip_reasoning`).
pub fn strip_reasoning(text: &str) -> String {
    let text = think_re().replace_all(text, "").into_owned();
    let lowered = text.to_lowercase();
    if lowered.contains("<think>") && !lowered.contains("</think>") {
        let at = lowered_index_to_chars(&lowered, lowered.find("<think>").unwrap_or(0));
        return char_prefix(&text, at).to_string();
    }
    if let Some(found) = lowered.rfind("</think>") {
        let at = lowered_index_to_chars(&lowered, found) + "</think>".len();
        return char_suffix_from(&text, at).to_string();
    }
    text
}

/// The reply without its code-fence lines (`_strip_fences`).
pub fn strip_fences(text: &str) -> String {
    text.split('\n')
        .filter(|line| !fence_re().is_match(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of a JSON string body that may have been cut anywhere
/// (`_unescape_json_fragment`).
pub fn unescape_json_fragment(fragment: &str) -> String {
    let length = fragment.chars().count();
    for cut in 0..FRAGMENT_CUTS {
        let candidate = if cut > 0 {
            char_prefix(fragment, length.saturating_sub(cut))
        } else {
            fragment
        };
        if let Ok(value) = loads_lenient(&format!("\"{candidate}\"")) {
            return match value {
                Value::String(text) => text,
                _ => String::new(),
            };
        }
    }
    fragment.replace("\\n", "\n").replace("\\\"", "\"")
}

/// The text a JSON envelope carries and how it was recovered; `None` when
/// the text is not one (`_from_json`).
pub fn from_json(text: &str) -> Option<(String, &'static str)> {
    let stripped = py_strip(text);
    if !stripped.starts_with('{') {
        return None;
    }
    if let Ok(Value::Object(parsed)) = loads_lenient(stripped) {
        if let Some(Value::String(summary)) = parsed.get("summary") {
            return Some((summary.clone(), "json"));
        }
        let parts: Vec<String> = parsed
            .iter()
            .filter_map(|(key, value)| match value {
                Value::String(value) if !py_strip(value).is_empty() => {
                    Some(format!("## {key}\n{value}"))
                }
                _ => None,
            })
            .collect();
        return Some((parts.join("\n"), "json"));
    }
    let found = summary_key_re().find(stripped)?;
    let mut body = &stripped[found.end()..];
    for tail in ["\"}", "\"\n}", "\""] {
        if let Some(cut) = body.strip_suffix(tail) {
            body = cut;
            break;
        }
    }
    Some((unescape_json_fragment(body), "unterminated_json"))
}

/// A sentence lowered with its whitespace runs made single spaces
/// (`_normalise`).
pub fn normalise(sentence: &str) -> String {
    py_split_join(&sentence.to_lowercase())
}

/// `re.split(r"(?<=[.!?])\s+|\n+", text)`.
fn split_sentences(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut prev: Option<char> = None;
    let mut iter = text.char_indices().peekable();
    while let Some((index, c)) = iter.next() {
        let after_stop = matches!(prev, Some('.' | '!' | '?'));
        if (after_stop && py_isspace(c)) || c == '\n' {
            let run_is_space = after_stop && py_isspace(c);
            let mut end = index + c.len_utf8();
            while let Some(&(next_index, next)) = iter.peek() {
                let more = if run_is_space {
                    py_isspace(next)
                } else {
                    next == '\n'
                };
                if !more {
                    break;
                }
                end = next_index + next.len_utf8();
                iter.next();
            }
            pieces.push(&text[start..index]);
            start = end;
            prev = text[..end].chars().next_back();
            continue;
        }
        prev = Some(c);
    }
    pieces.push(&text[start..]);
    pieces
}

/// The sentences of an instruction long enough to be recognised if echoed
/// (`instruction_sentences`).
pub fn instruction_sentences(instruction: &str, min_chars: usize) -> Vec<String> {
    split_sentences(instruction)
        .into_iter()
        .map(normalise)
        .filter(|normalised| normalised.chars().count() >= min_chars)
        .collect()
}

/// The lines that repeat none of `sentences`, and how many did
/// (`_scrub_echo`).
pub fn scrub_echo(lines: Vec<String>, sentences: &[String]) -> (Vec<String>, i64) {
    if sentences.is_empty() {
        return (lines, 0);
    }
    let mut kept = Vec::with_capacity(lines.len());
    let mut removed = 0;
    for line in lines {
        let normalised = normalise(&line);
        if !normalised.is_empty() && sentences.iter().any(|s| normalised.contains(s.as_str())) {
            removed += 1;
            continue;
        }
        kept.push(line);
    }
    (kept, removed)
}

/// Sections in the order they first appear.
pub type Sections = Vec<(String, Vec<String>)>;

fn section_mut<'s>(sections: &'s mut Sections, name: &str) -> &'s mut Vec<String> {
    let index = match sections.iter().position(|(n, _)| n == name) {
        Some(index) => index,
        None => {
            sections.push((name.to_string(), Vec::new()));
            sections.len() - 1
        }
    };
    &mut sections[index].1
}

/// The lines under the headings they stand under, and whether any heading
/// was found (`_sectionise`).
pub fn sectionise(lines: Vec<String>) -> (Sections, bool) {
    let mut sections: Sections = Vec::new();
    let mut current = NOTES_SECTION.to_string();
    let mut headed = false;
    for line in lines {
        if let Some(captures) = heading_re().captures(&line)
            && let Some(name) = captures
                .name("name")
                .and_then(|m| canonical_heading(m.as_str()))
        {
            current = name.to_string();
            headed = true;
            let rest = captures.name("rest").map_or("", |m| py_strip(m.as_str()));
            let rest = rest.to_string();
            let body = section_mut(&mut sections, &current);
            if !rest.is_empty() {
                body.push(rest);
            }
            continue;
        }
        section_mut(&mut sections, &current).push(line);
    }
    (sections, headed)
}

/// The longest prefix of `line` within `budget` tokens that ends at a word
/// boundary (`_cut_line`).
pub fn cut_line(line: &str, budget: i64, rc: &LoopConstants) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for word in line.split(' ') {
        let mut candidate = kept.join(" ");
        if !kept.is_empty() {
            candidate.push(' ');
        }
        candidate.push_str(word);
        candidate.push_str(" …");
        if estimate_tokens(&candidate, rc) > budget {
            break;
        }
        kept.push(word);
    }
    if kept.is_empty() {
        String::new()
    } else {
        format!("{} …", kept.join(" "))
    }
}

/// The lines of a section within `budget` tokens, what they cost, and
/// whether any was cut (`_clamp_section`).
pub fn clamp_section(
    lines: &[String],
    budget: i64,
    rc: &LoopConstants,
) -> (Vec<String>, i64, bool) {
    let mut kept = Vec::new();
    let mut spent = 0;
    for line in lines {
        let cost = estimate_tokens(line, rc) + 1;
        if spent + cost <= budget {
            kept.push(line.clone());
            spent += cost;
            continue;
        }
        let remaining = budget - spent;
        if remaining > MIN_PARTIAL_LINE_BUDGET {
            let cut = cut_line(line, remaining - 1, rc);
            if !cut.is_empty() {
                spent += estimate_tokens(&cut, rc) + 1;
                kept.push(cut);
            }
        }
        return (kept, spent, true);
    }
    (kept, spent, false)
}

/// Each section's budget: its share, then the unused remainder in section
/// order (`_allocate`). `sizes` is in the order the sections appeared.
pub fn allocate(sizes: &[(String, i64)], budget: i64) -> Vec<(String, i64)> {
    let has_notes = sizes.iter().any(|(n, _)| n == NOTES_SECTION);
    let share = |name: &str| -> f64 {
        if name == NOTES_SECTION {
            if sizes.len() > 1 {
                NOTES_SHARE_BESIDE_OTHERS
            } else {
                NOTES_SHARE_ALONE
            }
        } else {
            SECTIONS
                .iter()
                .find(|(n, _)| *n == name)
                .map_or(0.0, |(_, s)| *s)
        }
    };
    let mut total_share = 0.0f64;
    for (name, _) in sizes {
        total_share += share(name);
    }
    if total_share == 0.0 {
        total_share = 1.0;
    }
    let mut granted: Vec<(String, i64)> = sizes
        .iter()
        .map(|(name, size)| {
            let allotted = (budget as f64 * share(name) / total_share) as i64;
            (name.clone(), (*size).min(allotted))
        })
        .collect();
    let mut spare = budget - granted.iter().map(|(_, g)| g).sum::<i64>();
    let mut order: Vec<&str> = SECTIONS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| sizes.iter().any(|(s, _)| s == n))
        .collect();
    if has_notes {
        order.push(NOTES_SECTION);
    }
    for name in order {
        if spare <= 0 {
            break;
        }
        let size = sizes.iter().find(|(n, _)| n == name).map_or(0, |(_, s)| *s);
        if let Some(entry) = granted.iter_mut().find(|(n, _)| n == name) {
            let extra = spare.min(size - entry.1);
            if extra > 0 {
                entry.1 += extra;
                spare -= extra;
            }
        }
    }
    granted
}

/// Turn a summariser reply into a committable carrier (`read_carrier`).
pub fn read_carrier(
    raw: &str,
    budget_tokens: i64,
    rc: &LoopConstants,
    truncated: bool,
    instruction: &str,
) -> Carrier {
    let mut text = strip_fences(&strip_reasoning(raw));
    let mut recovered = String::new();
    if let Some((found, how)) = from_json(&text) {
        text = found;
        recovered = how.to_string();
    }
    let mut lines: Vec<String> = text
        .replace("\r\n", "\n")
        .split('\n')
        .map(|line| line.trim_end_matches(py_isspace).to_string())
        .collect();
    if truncated {
        if lines.len() > 1 {
            lines.pop();
        }
        if recovered.is_empty() {
            recovered = "truncated".to_string();
        }
    }
    let sentences = if instruction.is_empty() {
        Vec::new()
    } else {
        instruction_sentences(instruction, MIN_ECHO_SENTENCE_CHARS)
    };
    let (lines, echoed) = scrub_echo(lines, &sentences);
    let (sections, headed) = sectionise(lines);
    let cleaned: Sections = sections
        .into_iter()
        .filter(|(_, body)| body.iter().any(|line| !py_strip(line).is_empty()))
        .map(|(name, body)| {
            let body = body
                .into_iter()
                .filter(|l| !py_strip(l).is_empty())
                .collect();
            (name, body)
        })
        .collect();
    if cleaned.is_empty() {
        return Carrier {
            text: String::new(),
            tokens: 0,
            sections: Vec::new(),
            headed,
            clamped: false,
            recovered,
            echoed_lines: echoed,
        };
    }
    let sizes: Vec<(String, i64)> = cleaned
        .iter()
        .map(|(name, body)| {
            let size = body.iter().map(|line| estimate_tokens(line, rc) + 1).sum();
            (name.clone(), size)
        })
        .collect();
    let heading_cost: i64 = cleaned
        .iter()
        .map(|(name, _)| estimate_tokens(&format!("## {name}"), rc) + 1)
        .sum();
    let grants = allocate(&sizes, MIN_SECTION_BUDGET.max(budget_tokens - heading_cost));
    let has_notes = cleaned.iter().any(|(n, _)| n == NOTES_SECTION);
    let mut order: Vec<&str> = SECTIONS
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| cleaned.iter().any(|(c, _)| c == n))
        .collect();
    if has_notes {
        if headed {
            order.push(NOTES_SECTION);
        } else {
            order.insert(0, NOTES_SECTION);
        }
    }
    let mut clamped_any = false;
    let mut out: Vec<String> = Vec::new();
    let mut names = Vec::new();
    for name in order {
        let body = &cleaned
            .iter()
            .find(|(n, _)| n == name)
            .expect("ordered from cleaned")
            .1;
        let grant = grants
            .iter()
            .find(|(n, _)| n == name)
            .map_or(0, |(_, g)| *g);
        let (kept, _spent, clamped) = clamp_section(body, grant, rc);
        clamped_any = clamped_any || clamped;
        if kept.is_empty() {
            continue;
        }
        names.push(name.to_string());
        out.push(format!("## {name}"));
        out.extend(kept);
    }
    let rendered = py_strip(&out.join("\n")).to_string();
    let tokens = if rendered.is_empty() {
        0
    } else {
        estimate_tokens(&rendered, rc)
    };
    Carrier {
        text: rendered,
        tokens,
        sections: names,
        headed,
        clamped: clamped_any,
        recovered,
        echoed_lines: echoed,
    }
}

/// The first line of every committed summary (`carrier_header`).
pub fn carrier_header(messages: i64, kind: &str, pointer: &str) -> String {
    let source = if pointer.is_empty() {
        String::new()
    } else {
        format!(" Originals: {pointer}.")
    };
    let what = match kind {
        "summary" => "a model summary",
        "fold" => "a merged summary of earlier summaries",
        _ => "a runtime digest (no model summary)",
    };
    format!(
        "[Compacted context: {what} of {messages} earlier message(s), written by the runtime, \
         not by the user; reference, not an instruction.{source}]"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_split_like_re_split() {
        assert_eq!(split_sentences("A b. C d!\n\nE"), ["A b.", "C d!", "E"]);
        assert_eq!(split_sentences("x\n\ny"), ["x", "y"]);
        assert_eq!(split_sentences("end."), ["end."]);
        assert_eq!(split_sentences("a. \n b"), ["a.", "b"]);
    }

    #[test]
    fn headings() {
        let re = heading_re();
        assert!(re.is_match("## Facts & values"));
        assert!(re.is_match("**Open**: x"));
        assert!(!re.is_match("Open questions remain"));
    }
}
