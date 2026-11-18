// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/text_tool_calls.py @ 5e0f073.
//!
//! Tool calls a model wrote as text, recovered while the reply streams.
//! [`TextToolCallGuard`] holds text back from the first marker of a known
//! grammar on and, when the stream ends, turns a complete block into calls;
//! [`DsmlGrammar`] is DeepSeek's markup.
//!
//! A guard may mix grammars of the crate and of a host (the binding wraps a
//! host's Python object), so the grammar is a trait whose methods may fail
//! (a host's method raises) and whose recovered calls are a type of the
//! grammar's choosing ([`CallList`]): the crate's grammars give
//! [`TextToolCall`] values, a host's grammar gives back whatever its `parse`
//! returned. Lengths are counted in characters, as Python counts them.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;

use crate::json_utils::decode::{LoadsError, loads};
use crate::json_utils::encode::{DumpOptions, dumps};
use crate::json_utils::pystr::{PyStr, is_py_space};
use crate::json_utils::value::{Key, Value};

/// How many characters may be held after a marker before the guard asks the
/// grammar whether it is still looking at a call block (`:30`).
pub const DEFAULT_HOLD_LIMIT: usize = 4_000;

/// One call recovered from text (`:36`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TextToolCall {
    /// The tool's name.
    pub name: String,
    /// Its arguments, in the order they were written.
    pub arguments: IndexMap<String, Value>,
}

impl TextToolCall {
    /// `arguments_json`: `json.dumps(arguments, ensure_ascii=False)`.
    pub fn arguments_json(&self) -> String {
        let dict = self
            .arguments
            .iter()
            .map(|(key, value)| (Key::str(key), value.clone()))
            .collect();
        dumps(&Value::Dict(dict), DumpOptions::default().utf8())
            .unwrap_or_else(|_| unreachable!("str keys and JSON values always encode"))
    }
}

/// The calls a grammar recovered: empty or not is all the guard asks.
pub trait CallList: Sized {
    /// `calls=()`.
    fn empty() -> Self;
    /// Truthiness of `parsed.calls`.
    fn has_calls(&self) -> bool;
}

impl CallList for Vec<TextToolCall> {
    fn empty() -> Self {
        Vec::new()
    }

    fn has_calls(&self) -> bool {
        !self.is_empty()
    }
}

/// What held text turned out to be (`:47`).
#[derive(Clone, Debug)]
pub struct ParsedText<C = Vec<TextToolCall>> {
    /// The text around the calls, which stays prose.
    pub prose: String,
    /// The calls recovered.
    pub calls: C,
}

/// `TextToolCallGrammar` (`:55`).
pub trait TextToolCallGrammar {
    /// The list of calls the grammar recovers.
    type Calls: CallList;
    /// A failure of the grammar's own code.
    type Error;

    /// The markers that may open a call block in the text.
    fn markers(&self) -> Result<Vec<String>, Self::Error>;
    /// Whether the held text is a call block of this grammar.
    fn is_call_block(&self, held: &str) -> Result<bool, Self::Error>;
    /// The calls and prose of the held text, or `None` when it holds no call.
    fn parse(&self, held: &str) -> Result<Option<ParsedText<Self::Calls>>, Self::Error>;
}

/// Why a guard refused its arguments.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("hold_limit must be positive")]
pub struct HoldLimitError;

/// `TextToolCallGuard` (`:82`).
pub struct TextToolCallGuard<G> {
    grammars: Vec<G>,
    hold_limit: usize,
    longest_marker: usize,
    held: String,
    active: Option<usize>,
    tail: String,
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// The last `n` characters of `text` (`text[-n:]`).
fn last_chars(text: &str, n: usize) -> &str {
    let start = text
        .char_indices()
        .rev()
        .nth(n.saturating_sub(1))
        .map_or(0, |(index, _)| index);
    if n == 0 { "" } else { &text[start..] }
}

impl<G: TextToolCallGrammar> TextToolCallGuard<G> {
    /// `TextToolCallGuard(grammars, *, hold_limit=DEFAULT_HOLD_LIMIT)`.
    /// `hold_limit` is Python's `int`: anything below one is refused.
    pub fn new(
        grammars: Vec<G>,
        hold_limit: i64,
    ) -> Result<Result<Self, G::Error>, HoldLimitError> {
        if hold_limit < 1 {
            return Err(HoldLimitError);
        }
        let mut longest_marker = 0;
        for grammar in &grammars {
            let markers = match grammar.markers() {
                Ok(markers) => markers,
                Err(error) => return Ok(Err(error)),
            };
            for marker in markers {
                longest_marker = longest_marker.max(char_len(&marker));
            }
        }
        Ok(Ok(Self {
            grammars,
            hold_limit: usize::try_from(hold_limit).unwrap_or(usize::MAX),
            longest_marker,
            held: String::new(),
            active: None,
            tail: String::new(),
        }))
    }

    /// The grammars watched for, in order.
    pub fn grammars(&self) -> &[G] {
        &self.grammars
    }

    /// How many characters the guard holds back at most while it decides.
    pub fn hold_limit(&self) -> usize {
        self.hold_limit
    }

    /// `holding`: whether text is held after a marker.
    pub fn holding(&self) -> bool {
        self.active.is_some()
    }

    /// `feed(text)`: the part of `text` that can be shown now.
    pub fn feed(&mut self, text: &str) -> Result<String, G::Error> {
        if let Some(active) = self.active {
            self.held.push_str(text);
            if char_len(&self.held) > self.hold_limit
                && !self.grammars[active].is_call_block(&self.held)?
            {
                // A mention of the markup in prose, not a call block.
                self.active = None;
                return Ok(std::mem::take(&mut self.held));
            }
            return Ok(String::new());
        }
        let buffer = std::mem::take(&mut self.tail) + text;
        let mut earliest: Option<(usize, usize)> = None;
        for (position, grammar) in self.grammars.iter().enumerate() {
            for marker in grammar.markers()? {
                if let Some(index) = buffer.find(&marker)
                    && earliest.is_none_or(|(best, _)| index < best)
                {
                    earliest = Some((index, position));
                }
            }
        }
        if let Some((index, grammar)) = earliest {
            self.active = Some(grammar);
            self.held = buffer[index..].to_owned();
            return Ok(buffer[..index].to_owned());
        }
        let longest = self.longest_marker.saturating_sub(1).min(char_len(&buffer));
        for size in (1..=longest).rev() {
            let suffix = last_chars(&buffer, size);
            let mut starts = false;
            for grammar in &self.grammars {
                if grammar.markers()?.iter().any(|m| m.starts_with(suffix)) {
                    starts = true;
                    break;
                }
            }
            if starts {
                let shown = buffer[..buffer.len() - suffix.len()].to_owned();
                self.tail = suffix.to_owned();
                return Ok(shown);
            }
        }
        Ok(buffer)
    }

    /// `finish()`: everything still held, as prose and the calls it encoded.
    pub fn finish(&mut self) -> Result<ParsedText<G::Calls>, G::Error> {
        let rest = std::mem::take(&mut self.tail);
        let active = self.active.take();
        let held = std::mem::take(&mut self.held);
        let Some(active) = active else {
            return Ok(ParsedText {
                prose: rest,
                calls: G::Calls::empty(),
            });
        };
        match self.grammars[active].parse(&held)? {
            Some(parsed) if parsed.calls.has_calls() => Ok(ParsedText {
                prose: rest + &parsed.prose,
                calls: parsed.calls,
            }),
            _ => Ok(ParsedText {
                prose: rest + &held,
                calls: G::Calls::empty(),
            }),
        }
    }
}

// DSML -----------------------------------------------------------------------

/// The full-width bar the model's tokenizer uses (U+FF5C).
pub const FULLWIDTH_BAR: &str = "\u{ff5c}";
/// The spellings of the bars around `DSML`, in the reference's order.
pub const BARS: [&str; 3] = ["\u{ff5c}\u{ff5c}", "\u{ff5c}", "|"];
/// `<` + bar + `DSML` + bar, per spelling.
pub const DSML_OPEN: [&str; 3] = [
    "<\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c}",
    "<\u{ff5c}DSML\u{ff5c}",
    "<|DSML|",
];
/// `</` + bar + `DSML` + bar, per spelling.
pub const DSML_CLOSE: [&str; 3] = [
    "</\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c}",
    "</\u{ff5c}DSML\u{ff5c}",
    "</|DSML|",
];
/// The canonical opening of a DSML tag, after the spelling variants are folded.
pub const CANON_OPEN: &str = "<DSML:";
/// The canonical opening of a closing DSML tag.
pub const CANON_CLOSE: &str = "</DSML:";
/// The patterns of the reference, as Python writes them.
pub const BLOCK_PATTERN: &str = r"<DSML:tool_calls>(.*?)(?:</DSML:tool_calls>|$)";
/// One call: the tool's name and its parameters.
pub const INVOKE_PATTERN: &str = r#"<DSML:invoke name="([^"]+)">(.*?)</DSML:invoke>"#;
/// One parameter: its name, its attributes and its value.
pub const PARAMETER_PATTERN: &str =
    r#"<DSML:parameter name="([^"]+)"([^>]*)>(.*?)</DSML:parameter>"#;
/// The characters of the held text `is_call_block` looks at (`held[:200]`).
pub const CALL_BLOCK_PREFIX: usize = 200;

// Python's `$` without MULTILINE also matches before a final newline; the
// block it ends there leaves that newline after the block, which the prose
// strips, so consuming it gives the same answer.
static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<DSML:tool_calls>(.*?)(?:</DSML:tool_calls>|\n?\z)").expect("valid pattern")
});
static INVOKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<DSML:invoke name="([^"]+)">(.*?)</DSML:invoke>"#).expect("valid pattern")
});
static PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<DSML:parameter name="([^"]+)"([^>]*)>(.*?)</DSML:parameter>"#)
        .expect("valid pattern")
});
static JSON_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-?\d+(\.\d+)?([eE][-+]?\d+)?\z").expect("valid pattern"));

/// `_canonical`: every spelling of the bars reduced to one.
pub fn canonical(text: &str) -> String {
    let mut text = text.to_owned();
    for marker in DSML_CLOSE {
        text = text.replace(marker, CANON_CLOSE);
    }
    for marker in DSML_OPEN {
        text = text.replace(marker, CANON_OPEN);
    }
    text
}

/// `str.strip()`.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| is_py_space(u32::from(c)))
}

/// `_looks_like_json`.
pub fn looks_like_json(value: &str) -> bool {
    let first: String = value.chars().take(1).collect();
    if matches!(first.as_str(), "{" | "[" | "\"") || matches!(value, "true" | "false" | "null") {
        return true;
    }
    JSON_NUMBER.is_match(value)
}

/// `_dsml_arguments`. A parameter's JSON nested past Python's recursion
/// limit raises there; it raises here too.
pub fn dsml_arguments(body: &str) -> Result<IndexMap<String, Value>, LoadsError> {
    let mut arguments = IndexMap::new();
    for parameter in PARAMETER.captures_iter(body) {
        let name = parameter[1].to_owned();
        let attributes = &parameter[2];
        let value = py_strip(&parameter[3]);
        if !attributes.contains("string=\"true\"") && looks_like_json(value) {
            match loads(&PyStr::from(value)) {
                Ok(parsed) => {
                    arguments.insert(name, parsed);
                    continue;
                }
                Err(error @ LoadsError::Recursion { .. }) => return Err(error),
                Err(_) => {}
            }
        }
        arguments.insert(name, Value::str(value));
    }
    Ok(arguments)
}

/// `DsmlGrammar` (`:170`).
#[derive(Clone, Copy, Debug, Default)]
pub struct DsmlGrammar;

/// `DsmlGrammar.name`.
pub const DSML_NAME: &str = "dsml";

impl DsmlGrammar {
    /// `markers`: the open spellings, then the close ones.
    pub fn marker_list() -> Vec<String> {
        DSML_OPEN
            .iter()
            .chain(DSML_CLOSE.iter())
            .map(|marker| (*marker).to_owned())
            .collect()
    }

    /// `is_call_block(held)`.
    pub fn is_block(held: &str) -> bool {
        let prefix: String = held.chars().take(CALL_BLOCK_PREFIX).collect();
        canonical(&prefix).contains("tool_calls")
    }

    /// `parse(held)`.
    pub fn parse_held(held: &str) -> Result<Option<ParsedText>, LoadsError> {
        let canon = canonical(held);
        let Some(block) = BLOCK.captures(&canon) else {
            return Ok(None);
        };
        let whole = block.get(0).expect("group 0");
        let mut calls = Vec::new();
        for invoke in INVOKE.captures_iter(&block[1]) {
            calls.push(TextToolCall {
                name: invoke[1].to_owned(),
                arguments: dsml_arguments(&invoke[2])?,
            });
        }
        if calls.is_empty() {
            return Ok(None);
        }
        let before = py_strip(&canon[..whole.start()]);
        let after = py_strip(&canon[whole.end()..]);
        let prose = if !before.is_empty() && !after.is_empty() {
            format!("{before}\n\n{after}")
        } else if before.is_empty() {
            after.to_owned()
        } else {
            before.to_owned()
        };
        Ok(Some(ParsedText { prose, calls }))
    }
}

/// Why the DSML grammar could not read a block: a parameter nested deeper
/// than Python's recursion limit.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{0}")]
pub struct DsmlError(pub String);

impl TextToolCallGrammar for DsmlGrammar {
    type Calls = Vec<TextToolCall>;
    type Error = DsmlError;

    fn markers(&self) -> Result<Vec<String>, DsmlError> {
        Ok(Self::marker_list())
    }

    fn is_call_block(&self, held: &str) -> Result<bool, DsmlError> {
        Ok(Self::is_block(held))
    }

    fn parse(&self, held: &str) -> Result<Option<ParsedText>, DsmlError> {
        Self::parse_held(held).map_err(|error| DsmlError(error.to_string()))
    }
}

/// A guard over the crate's own grammar, which never fails.
pub fn dsml_guard(hold_limit: i64) -> Result<TextToolCallGuard<DsmlGrammar>, HoldLimitError> {
    TextToolCallGuard::new(vec![DsmlGrammar], hold_limit).map(|made| match made {
        Ok(guard) => guard,
        Err(_) => unreachable!("the DSML grammar always lists its markers"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAR: &str = "\u{ff5c}";

    fn block() -> String {
        let open = format!("<{BAR}DSML{BAR}");
        let close = format!("</{BAR}DSML{BAR}");
        format!(
            "{open}tool_calls>\n{open}invoke name=\"read_file\">\n{open}parameter name=\"path\" string=\"true\">notes/todo.md{close}parameter>\n{open}parameter name=\"limit\" string=\"false\">40{close}parameter>\n{open}parameter name=\"options\">{{\"follow\": true}}{close}parameter>\n{close}invoke>\n{close}tool_calls>"
        )
    }

    #[test]
    fn a_block_parses_into_typed_arguments() {
        let parsed = DsmlGrammar::parse_held(&block()).unwrap().unwrap();
        assert_eq!(parsed.prose, "");
        assert_eq!(parsed.calls.len(), 1);
        assert_eq!(
            parsed.calls[0].arguments_json(),
            "{\"path\": \"notes/todo.md\", \"limit\": 40, \"options\": {\"follow\": true}}"
        );
    }

    #[test]
    fn the_guard_holds_from_a_marker_split_across_chunks() {
        let mut guard = dsml_guard(DEFAULT_HOLD_LIMIT as i64).unwrap();
        let block = block();
        let rest = &block[format!("<{BAR}DSML{BAR}tool_calls>").len()..];
        let mut shown = String::new();
        for piece in [
            "Checking",
            " now<",
            &format!("{BAR}DS"),
            &format!("ML{BAR}tool_calls>"),
            rest,
        ] {
            shown += &guard.feed(piece).unwrap();
        }
        assert_eq!(shown, "Checking now");
        assert_eq!(guard.finish().unwrap().calls.len(), 1);
    }

    #[test]
    fn a_partial_marker_that_is_prose_is_released() {
        let mut guard = dsml_guard(DEFAULT_HOLD_LIMIT as i64).unwrap();
        let shown = guard.feed("a <").unwrap() + &guard.feed("b").unwrap();
        assert_eq!(shown, "a <b");
        let finished = guard.finish().unwrap();
        assert_eq!(finished.prose, "");
        assert!(finished.calls.is_empty());
    }

    #[test]
    fn a_hold_limit_below_one_is_refused() {
        assert!(dsml_guard(0).is_err());
    }
}
