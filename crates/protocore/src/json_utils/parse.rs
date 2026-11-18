// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The parsing entry points of `protocore.json_utils`: the depth bound, the
//! lenient and strict parses, candidate extraction, repair of a truncated
//! document and the streaming accumulator.
//!
//! Each function answers what the reference function of the same name
//! answers, its exceptions included: [`ParseError`] names the Python
//! exception (`OutputParserException`, `JSONNestingDepthExceeded`, and the
//! `ValueError` / `TypeError` / `OverflowError` the reference lets through
//! uncaught) and carries the reference's message.

use std::fmt;

use super::decode::{DecodeError, LoadsError, loads_bytes};
use super::encode::{DumpOptions, EncodeError, dumps};
use super::literal::{LiteralError, LiteralErrorKind, literal_eval, normalise};
use super::pystr::{CodePoints, PyStr, count_chars, decode_at, py_rstrip, py_strip};
use super::thinking::{json_fences, strip_thinking};
use super::value::{Dict, Value};
use crate::constants::{MAX_DATA_NESTING_DEPTH, MAX_STRUCTURED_JSON_CHARS};

/// The reference's default depth bound, as the parsers take it.
pub const DEFAULT_MAX_DEPTH: i64 = MAX_DATA_NESTING_DEPTH as i64;

/// What the exception was raised from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    /// Raised with no exception being handled.
    None,
    /// `raise ... from None`.
    Suppressed,
    /// `raise ... from exc` with a `json.JSONDecodeError` of `doc`.
    Decode {
        /// The decoder's error.
        error: DecodeError,
        /// The document it was decoding.
        doc: PyStr,
    },
    /// `raise ... from exc` with the literal rescue's refusal.
    Literal(LiteralError),
}

/// An exception of the reference's parsers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// `OutputParserException(message)`.
    OutputParser {
        /// The exception's message.
        message: String,
        /// What it was raised from.
        cause: Cause,
    },
    /// `JSONNestingDepthExceeded(message)`, a subclass of the former.
    NestingDepth(String),
    /// A `ValueError` the reference does not catch (an integer past the
    /// digit limit).
    Value(String),
    /// A `TypeError` the reference does not catch (`json.dumps` of a key).
    Type(String),
    /// An `OverflowError` the reference does not catch.
    Overflow(String),
    /// The `RecursionError` of a document nested past what the scanner
    /// walks.
    Recursion(String),
}

impl ParseError {
    fn output(message: impl Into<String>, cause: Cause) -> Self {
        Self::OutputParser {
            message: message.into(),
            cause,
        }
    }

    /// Whether `except OutputParserException` catches it.
    pub fn is_output_parser(&self) -> bool {
        matches!(self, Self::OutputParser { .. } | Self::NestingDepth(_))
    }

    /// The exception's message.
    pub fn message(&self) -> &str {
        match self {
            Self::OutputParser { message, .. } => message,
            Self::NestingDepth(message)
            | Self::Value(message)
            | Self::Type(message)
            | Self::Overflow(message)
            | Self::Recursion(message) => message,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ParseError {}

impl From<EncodeError> for ParseError {
    fn from(error: EncodeError) -> Self {
        match error {
            EncodeError::Type(message) => Self::Type(message),
            EncodeError::Value(message) => Self::Value(message),
        }
    }
}

/// A `json.loads` failure that is not a `JSONDecodeError`, which the
/// reference's `except json.JSONDecodeError` lets through.
fn uncaught(error: &LoadsError) -> Option<ParseError> {
    match error {
        LoadsError::IntDigits { .. } => Some(ParseError::Value(error.to_string())),
        LoadsError::Recursion { .. } => Some(ParseError::Recursion(error.to_string())),
        LoadsError::Decode(_) => None,
    }
}

// --- the depth bound ----------------------------------------------------------

/// `_exceeds_nesting_depth`: whether `text` opens more than `max_depth`
/// nested containers, quoted brackets not counted.
pub fn exceeds_nesting_depth(text: &[u8], max_depth: i64) -> bool {
    let mut depth: i64 = 0;
    let mut in_string = false;
    let mut escape = false;
    for &byte in text {
        if in_string {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return true;
                }
            }
            b'}' | b']' if depth > 0 => depth -= 1,
            _ => {}
        }
    }
    false
}

/// `_reject_deep_nesting`.
pub fn reject_deep_nesting(text: &[u8], max_depth: i64) -> Result<(), ParseError> {
    if exceeds_nesting_depth(text, max_depth) {
        return Err(ParseError::NestingDepth(format!(
            "json nesting exceeds {max_depth} levels — refusing to parse; a document this \
             deep would exhaust the interpreter stack in the JSON scanner rather than fail as \
             invalid input"
        )));
    }
    Ok(())
}

// --- lenient and strict parses ---------------------------------------------------

/// `_parse_any`: `json.loads`, then the Python-literal rescue for text
/// framed by brackets.
pub fn parse_any(candidate: &[u8], max_depth: i64) -> Result<Value, ParseError> {
    reject_deep_nesting(candidate, max_depth)?;
    let error = match loads_bytes(candidate) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    if let Some(error) = uncaught(&error) {
        return Err(error);
    }
    let stripped = py_strip(candidate);
    if !matches!(stripped.first(), Some(b'{' | b'['))
        || !matches!(stripped.last(), Some(b'}' | b']'))
    {
        return Err(ParseError::output("invalid_json_output", Cause::Suppressed));
    }
    match literal_eval(candidate) {
        Ok(literal) => normalise(literal)
            .ok_or_else(|| ParseError::output("invalid_json_output", Cause::Suppressed)),
        Err(error) if error.kind == LiteralErrorKind::Overflow => {
            Err(ParseError::Overflow(error.message))
        }
        Err(error) => Err(ParseError::output(
            "invalid_json_output",
            Cause::Literal(error),
        )),
    }
}

/// `_extract_json_slice`: the first balanced object or array of `text`.
pub fn extract_json_slice(text: &[u8], max_depth: i64) -> Result<PyStr, ParseError> {
    let stripped = py_strip(text);
    if stripped.is_empty() {
        return Err(ParseError::output("empty_output", Cause::None));
    }
    match parse_any(stripped, max_depth) {
        Ok(_) => return Ok(PyStr::from_slice(stripped)),
        Err(ParseError::OutputParser { .. }) => {}
        Err(error) => return Err(error),
    }
    let start = stripped
        .iter()
        .position(|byte| matches!(byte, b'{' | b'['))
        .ok_or_else(|| ParseError::output("no_json_found", Cause::None))?;
    let candidate = &stripped[start..];
    let mut in_string = false;
    let mut escape = false;
    let mut stack: Vec<u8> = Vec::new();
    for (index, &byte) in candidate.iter().enumerate() {
        if in_string {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' if stack.last() == Some(&byte) => {
                stack.pop();
                if stack.is_empty() {
                    return Ok(PyStr::from_slice(&candidate[..=index]));
                }
            }
            _ => {}
        }
    }
    Ok(PyStr::from_slice(candidate))
}

fn refuse_oversized(text: &PyStr) -> Result<(), ParseError> {
    if count_chars(text.as_bytes()) > MAX_STRUCTURED_JSON_CHARS {
        return Err(ParseError::output(
            format!("input exceeds MAX_STRUCTURED_JSON_CHARS ({MAX_STRUCTURED_JSON_CHARS})"),
            Cause::None,
        ));
    }
    Ok(())
}

/// `parse_complete_json_any`: any JSON value, lenient extraction.
pub fn parse_complete_json_any(text: &PyStr, max_depth: i64) -> Result<Value, ParseError> {
    refuse_oversized(text)?;
    let prepared = strip_thinking(text);
    let prepared = py_strip(prepared.as_bytes());
    if prepared.is_empty() {
        return Err(ParseError::output("empty_output", Cause::None));
    }
    let candidate = extract_json_slice(prepared, max_depth)?;
    parse_any(candidate.as_bytes(), max_depth)
}

/// `parse_complete_json`: a complete JSON object.
pub fn parse_complete_json(text: &PyStr, max_depth: i64) -> Result<Dict, ParseError> {
    refuse_oversized(text)?;
    let cleaned = strip_thinking(text);
    let cleaned = py_strip(cleaned.as_bytes());
    reject_deep_nesting(cleaned, max_depth)?;
    let value = match loads_bytes(cleaned) {
        Ok(value) => value,
        Err(LoadsError::Decode(error)) => {
            return Err(ParseError::output(
                format!("failed to parse JSON: {error}"),
                Cause::Decode {
                    error,
                    doc: PyStr::from_slice(cleaned),
                },
            ));
        }
        Err(error) => return Err(uncaught(&error).unwrap_or(ParseError::Value(error.to_string()))),
    };
    match value.into_dict() {
        Ok(dict) => Ok(dict),
        Err(other) => Err(ParseError::output(
            format!("expected JSON object, got {}", other.type_name()),
            Cause::None,
        )),
    }
}

/// `is_strict_json_text`.
pub fn is_strict_json_text(text: &PyStr, max_depth: i64) -> Result<bool, ParseError> {
    let stripped = py_strip(text.as_bytes());
    if stripped.is_empty() || exceeds_nesting_depth(stripped, max_depth) {
        return Ok(false);
    }
    match loads_bytes(stripped) {
        Ok(_) => Ok(true),
        Err(error) => uncaught(&error).map_or(Ok(false), Err),
    }
}

// --- candidates in mixed text -------------------------------------------------------

/// `structured_json_candidates`: every top-level object span that parses.
pub fn structured_json_candidates(text: &PyStr) -> Result<Vec<Dict>, ParseError> {
    if count_chars(text.as_bytes()) > MAX_STRUCTURED_JSON_CHARS {
        return Ok(Vec::new());
    }
    let cleaned = strip_thinking(text);
    let cleaned = cleaned.as_bytes();
    let mut candidates = Vec::new();
    let mut depth: i64 = 0;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escape = false;
    for (index, &byte) in cleaned.iter().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        match byte {
            b'\\' => {
                escape = true;
                continue;
            }
            b'"' => {
                in_string = !in_string;
                continue;
            }
            _ if in_string => continue,
            b'{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0
                    && let Some(from) = start.take()
                {
                    let fragment = &cleaned[from..=index];
                    if exceeds_nesting_depth(fragment, DEFAULT_MAX_DEPTH) {
                        continue;
                    }
                    match loads_bytes(fragment).map(Value::into_dict) {
                        Ok(Ok(dict)) => candidates.push(dict),
                        Ok(Err(_)) => {}
                        Err(error) => {
                            if let Some(error) = uncaught(&error) {
                                return Err(error);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(candidates)
}

/// The words a fence's first line names JSON with.
const FENCE_LANGUAGES: [&str; 3] = ["json", "javascript", "js"];
/// A Markdown fence.
const FENCE: &[u8] = b"```";

/// `structured_json_strings`: raw candidate strings, deduplicated.
pub fn structured_json_strings(raw_text: &PyStr) -> Result<Vec<PyStr>, ParseError> {
    if count_chars(raw_text.as_bytes()) > MAX_STRUCTURED_JSON_CHARS {
        return Ok(Vec::new());
    }
    let stripped = strip_thinking(raw_text);
    let text = py_strip(stripped.as_bytes());
    let mut candidates: Vec<&[u8]> = Vec::new();
    if !text.is_empty() {
        candidates.push(text);
    }
    for range in json_fences(text) {
        let inner = py_strip(&text[range]);
        if !inner.is_empty() {
            candidates.push(inner);
        }
    }
    if text.starts_with(FENCE) && text.ends_with(FENCE) {
        let mut inner = if text.len() >= 2 * FENCE.len() {
            py_strip(&text[FENCE.len()..text.len() - FENCE.len()])
        } else {
            &[][..]
        };
        if let Some(newline) = inner.iter().position(|byte| *byte == b'\n') {
            let language = py_strip(&inner[..newline]);
            if FENCE_LANGUAGES
                .iter()
                .any(|word| language.eq_ignore_ascii_case(word.as_bytes()))
            {
                inner = py_strip(&inner[newline + 1..]);
            }
        } else if inner.len() >= 4 && inner[..4].eq_ignore_ascii_case(b"json") {
            inner = py_strip(&inner[4..]);
        }
        if !inner.is_empty() {
            candidates.push(inner);
        }
    }
    let slice_between = |open: u8, close: u8| -> Option<&[u8]> {
        let first = text.iter().position(|byte| *byte == open)?;
        let last = text.iter().rposition(|byte| *byte == close)?;
        (first < last).then(|| py_strip(&text[first..=last]))
    };
    if let Some(slice) = slice_between(b'{', b'}') {
        candidates.push(slice);
    }
    if let Some(slice) = slice_between(b'[', b']') {
        candidates.push(slice);
    }
    let text_owned = PyStr::from_slice(text);
    let repaired = PartialJSONParser::default().parse(&text_owned)?;
    let dumped = match repaired {
        Some(value) => Some(dumps(&value, DumpOptions::default())?),
        None => None,
    };
    if let Some(dumped) = &dumped {
        candidates.push(dumped.as_bytes());
    }
    let mut unique: Vec<PyStr> = Vec::new();
    for candidate in candidates {
        if !unique.iter().any(|seen| seen.as_bytes() == candidate) {
            unique.push(PyStr::from_slice(candidate));
        }
    }
    Ok(unique)
}

// --- atoms and the repair of a truncated document --------------------------------

/// What an [`Atom`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AtomKind {
    /// One string literal (`"string"`).
    String,
    /// One run of JSON whitespace (`"space"`).
    Space,
    /// One other character (`"char"`).
    Char,
}

impl AtomKind {
    /// The reference's name of the kind (`_ATOM_STRING`, ...).
    pub const fn name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Space => "space",
            Self::Char => "char",
        }
    }
}

/// `_Atom`: one string literal, one whitespace run or one other character,
/// as a byte range of the text it was cut from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Atom {
    /// What the atom is.
    pub kind: AtomKind,
    /// Where it starts in the text, in bytes.
    pub start: usize,
    /// Where it ends.
    pub end: usize,
    /// Whether a string literal is closed (always true for other atoms).
    pub closed: bool,
}

/// The reference's JSON whitespace (`_JSON_WHITESPACE`).
pub const JSON_WHITESPACE: &str = " \t\n\r";

fn is_json_whitespace(byte: u8) -> bool {
    JSON_WHITESPACE.as_bytes().contains(&byte)
}

/// `_atomise`.
pub fn atomise(text: &[u8]) -> Vec<Atom> {
    let mut atoms = Vec::new();
    let length = text.len();
    let mut index = 0;
    while index < length {
        let byte = text[index];
        if byte == b'"' {
            let mut cursor = index + 1;
            let mut closed = false;
            while cursor < length {
                let current = text[cursor];
                if current == b'\\' {
                    cursor += 2;
                    continue;
                }
                cursor += 1;
                if current == b'"' {
                    closed = true;
                    break;
                }
            }
            let cursor = cursor.min(length);
            atoms.push(Atom {
                kind: AtomKind::String,
                start: index,
                end: cursor,
                closed,
            });
            index = cursor;
            continue;
        }
        if is_json_whitespace(byte) {
            let mut cursor = index;
            while cursor < length && is_json_whitespace(text[cursor]) {
                cursor += 1;
            }
            atoms.push(Atom {
                kind: AtomKind::Space,
                start: index,
                end: cursor,
                closed: true,
            });
            index = cursor;
            continue;
        }
        let (_, len) = decode_at(text, index);
        atoms.push(Atom {
            kind: AtomKind::Char,
            start: index,
            end: index + len,
            closed: true,
        });
        index += len;
    }
    atoms
}

/// `PartialJSONParser._cleanup_dangling_tokens`: drop trailing commas and
/// value-less keys before a closer, in one right-to-left pass.
pub fn cleanup_dangling_tokens(candidate: &[u8]) -> PyStr {
    let atoms = atomise(candidate);
    let mut dropped = vec![false; atoms.len()];
    let char_is = |atom: &Atom, set: &[u8]| {
        atom.kind == AtomKind::Char
            && atom.end - atom.start == 1
            && set.contains(&candidate[atom.start])
    };
    let previous_significant = |dropped: &[bool], index: usize| -> Option<usize> {
        (0..index)
            .rev()
            .find(|&cursor| !dropped[cursor] && atoms[cursor].kind != AtomKind::Space)
    };
    let is_value_less_key = |dropped: &[bool], index: usize| -> bool {
        let atom = &atoms[index];
        if atom.kind != AtomKind::String || !atom.closed {
            return false;
        }
        previous_significant(dropped, index).is_some_and(|before| char_is(&atoms[before], b"{,"))
    };
    let cascade = |dropped: &mut Vec<bool>, mut boundary: usize, closer: Option<u8>| loop {
        let Some(previous) = previous_significant(dropped, boundary) else {
            return;
        };
        let atom = &atoms[previous];
        if char_is(atom, b",") {
            dropped[previous..boundary].fill(true);
            boundary = previous;
            continue;
        }
        if closer == Some(b'}') && is_value_less_key(dropped, previous) {
            dropped[previous..boundary].fill(true);
            boundary = previous;
            continue;
        }
        if !char_is(atom, b":") {
            return;
        }
        let Some(key) = previous_significant(dropped, previous) else {
            return;
        };
        if atoms[key].kind != AtomKind::String || !atoms[key].closed {
            return;
        }
        dropped[key..boundary].fill(true);
        boundary = key;
    };
    cascade(&mut dropped, atoms.len(), None);
    for index in (0..atoms.len()).rev() {
        if dropped[index] {
            continue;
        }
        let atom = &atoms[index];
        if char_is(atom, b"}]") {
            cascade(&mut dropped, index, Some(candidate[atom.start]));
        }
    }
    let mut out = Vec::with_capacity(candidate.len());
    for (atom, gone) in atoms.iter().zip(&dropped) {
        if !gone {
            out.extend_from_slice(&candidate[atom.start..atom.end]);
        }
    }
    PyStr::from_slice(py_rstrip(&out))
}

/// `PartialJSONParser`: repair-and-parse for truncated JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PartialJSONParser {
    /// The deepest nesting a document may have.
    pub max_depth: i64,
}

impl Default for PartialJSONParser {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

impl PartialJSONParser {
    /// A parser refusing documents nested past `max_depth`.
    pub const fn new(max_depth: i64) -> Self {
        Self { max_depth }
    }

    /// `parse`: the value, or `None` when even the repair does not parse.
    pub fn parse(&self, text: &PyStr) -> Result<Option<Value>, ParseError> {
        self.parse_with_flag(text).map(|(value, _)| value)
    }

    /// `parse_with_flag`: `(value, was_repaired)`.
    ///
    /// A document that is JSON `null` reads as `None`, as in the reference,
    /// where the parsed `None` and "nothing parsed" are one value: callers
    /// that test the result for `None` treat both alike.
    pub fn parse_with_flag(&self, text: &PyStr) -> Result<(Option<Value>, bool), ParseError> {
        self.parse_with_flag_any(text).map(|(value, repaired)| {
            (
                value.filter(|value| !matches!(value, Value::None)),
                repaired,
            )
        })
    }

    fn parse_with_flag_any(&self, text: &PyStr) -> Result<(Option<Value>, bool), ParseError> {
        let stripped = strip_thinking(text);
        let prepared = PyStr::from_slice(py_strip(stripped.as_bytes()));
        if prepared.is_empty() {
            return Ok((None, false));
        }
        reject_deep_nesting(prepared.as_bytes(), self.max_depth)?;
        match parse_complete_json_any(&prepared, self.max_depth) {
            Ok(value) => return Ok((Some(value), false)),
            Err(error) if error.is_output_parser() => {}
            Err(error) => return Err(error),
        }
        let repaired = match self.repair(&prepared) {
            Ok(repaired) => repaired,
            Err(error) if error.is_output_parser() => return Ok((None, false)),
            Err(error) => return Err(error),
        };
        match parse_any(repaired.as_bytes(), self.max_depth) {
            Ok(value) => Ok((Some(value), true)),
            Err(error) if error.is_output_parser() => Ok((None, false)),
            Err(error) => Err(error),
        }
    }

    /// `repair`: close what is open, drop what dangles.
    pub fn repair(&self, text: &PyStr) -> Result<PyStr, ParseError> {
        let source = extract_json_slice(strip_thinking(text).as_bytes(), self.max_depth)?;
        let mut started = false;
        let mut in_string = false;
        let mut escape = false;
        let mut stack: Vec<u8> = Vec::new();
        let mut out: Vec<u8> = Vec::with_capacity(source.len_bytes());
        for &byte in source.as_bytes() {
            if !started {
                if !matches!(byte, b'{' | b'[') {
                    continue;
                }
                started = true;
            }
            out.push(byte);
            if in_string {
                if escape {
                    escape = false;
                } else if byte == b'\\' {
                    escape = true;
                } else if byte == b'"' {
                    in_string = false;
                }
                continue;
            }
            match byte {
                b'"' => in_string = true,
                b'{' => stack.push(b'}'),
                b'[' => stack.push(b']'),
                b'}' | b']' if stack.last() == Some(&byte) => {
                    stack.pop();
                }
                _ => {}
            }
        }
        let mut repaired = cleanup_dangling_tokens(py_strip(&out)).into_bytes();
        if in_string {
            repaired.push(b'"');
        }
        while let Some(closer) = stack.pop() {
            repaired.push(closer);
        }
        Ok(cleanup_dangling_tokens(&repaired))
    }
}

// --- the streaming accumulator ---------------------------------------------------------

/// `StreamingJSONParser`: a depth-balanced accumulator that emits the first
/// complete value.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamingJSONParser {
    /// The deepest nesting a document may have.
    pub max_depth: i64,
    buffer: Vec<u8>,
    depth: i64,
    in_string: bool,
    escape: bool,
    started: bool,
}

impl Default for StreamingJSONParser {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_DEPTH)
    }
}

impl StreamingJSONParser {
    /// A parser refusing documents nested past `max_depth`.
    pub const fn new(max_depth: i64) -> Self {
        Self {
            max_depth,
            buffer: Vec::new(),
            depth: 0,
            in_string: false,
            escape: false,
            started: false,
        }
    }

    /// `reset`.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.depth = 0;
        self.in_string = false;
        self.escape = false;
        self.started = false;
    }

    /// `buffer_text`.
    pub fn buffer_text(&self) -> PyStr {
        PyStr::from_slice(&self.buffer)
    }

    /// The text consumed and not yet emitted, as bytes.
    pub fn buffer_bytes(&self) -> &[u8] {
        &self.buffer
    }

    /// How deep the open containers nest now.
    pub const fn depth(&self) -> i64 {
        self.depth
    }

    /// Whether the parser is inside a string literal.
    pub const fn in_string(&self) -> bool {
        self.in_string
    }

    /// Whether the last character was a backslash inside a string.
    pub const fn escape(&self) -> bool {
        self.escape
    }

    /// Whether a value has started.
    pub const fn started(&self) -> bool {
        self.started
    }

    /// `consume`: the parsed value once the outermost container balances;
    /// the rest of that chunk is dropped, as in the reference.
    pub fn consume(&mut self, chunk: &PyStr) -> Result<Option<Value>, ParseError> {
        for (_, cp) in CodePoints::new(chunk.as_bytes()) {
            if let Some(value) = self.consume_char(cp)? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// `_consume_char`.
    pub fn consume_char(&mut self, cp: u32) -> Result<Option<Value>, ParseError> {
        let structural = u8::try_from(cp).ok();
        if !self.started {
            if !matches!(structural, Some(b'{' | b'[')) {
                return Ok(None);
            }
            self.started = true;
        }
        super::pystr::push_code_point(&mut self.buffer, cp);
        if self.in_string {
            if self.escape {
                self.escape = false;
            } else if structural == Some(b'\\') {
                self.escape = true;
            } else if structural == Some(b'"') {
                self.in_string = false;
            }
            return Ok(None);
        }
        match structural {
            Some(b'"') => self.in_string = true,
            Some(b'{' | b'[') => {
                self.depth += 1;
                if self.depth > self.max_depth {
                    self.reset();
                    return Err(ParseError::NestingDepth(format!(
                        "json nesting exceeds {} levels in the streamed payload — parser state \
                         reset",
                        self.max_depth
                    )));
                }
            }
            Some(b'}' | b']') => {
                self.depth -= 1;
                if self.depth == 0 {
                    let candidate = py_strip(&self.buffer);
                    return match parse_any(candidate, self.max_depth) {
                        Ok(value) => {
                            self.reset();
                            Ok(Some(value))
                        }
                        Err(error) if error.is_output_parser() => Ok(None),
                        Err(error) => Err(error),
                    };
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_utils::value::Key;

    fn text(value: &str) -> PyStr {
        PyStr::from(value)
    }

    #[test]
    fn repair_keeps_the_complete_records() {
        let raw = "{\"facts\": [{\"text\": \"a\", \"confidence\": 0.9}, {\"te";
        let (value, repaired) = PartialJSONParser::default()
            .parse_with_flag(&text(raw))
            .expect("no error");
        assert!(repaired);
        let facts = value
            .as_ref()
            .and_then(|value| value.get("facts"))
            .and_then(Value::as_list);
        assert_eq!(facts.map(<[_]>::len), Some(2));
        assert_eq!(
            facts.and_then(|facts| facts[1].as_dict()).map(Dict::len),
            Some(0)
        );
    }

    #[test]
    fn dangling_keys_and_commas_go() {
        let parser = PartialJSONParser::default();
        for (raw, expected) in [
            ("{\"a\": 1, \"b\": 2,}", "{\"a\": 1, \"b\": 2}"),
            ("{\"a\": 1, \"c\":", "{\"a\": 1}"),
            ("{\"a\": 1, \"c\": }", "{\"a\": 1}"),
            ("[1, 2, 3", "[1, 2, 3]"),
        ] {
            let value = parser
                .parse(&text(raw))
                .expect("no error")
                .expect("a value");
            let expected = loads_bytes(expected.as_bytes()).expect("json");
            assert_eq!(value, expected, "{raw}");
        }
        assert_eq!(parser.parse(&text("totally not json")), Ok(None));
    }

    #[test]
    fn the_streaming_accumulator_resets_after_a_value() {
        let mut parser = StreamingJSONParser::default();
        assert_eq!(parser.consume(&text("garbage {\"a\":")), Ok(None));
        let value = parser
            .consume(&text(" [1, 2]}"))
            .expect("no error")
            .expect("value");
        assert_eq!(
            value.get("a"),
            Some(&Value::List(vec![Value::int(1), Value::int(2)]))
        );
        assert!(parser.buffer_text().is_empty());
        let deep = format!("{}1{}", "{\"a\":".repeat(300), "}".repeat(300));
        assert!(matches!(
            parser.consume(&text(&deep)),
            Err(ParseError::NestingDepth(_))
        ));
        assert!(
            parser
                .consume(&text("{\"ok\": 1}"))
                .expect("no error")
                .is_some()
        );
    }

    #[test]
    fn candidates_skip_quoted_braces() {
        let found = structured_json_candidates(&text("x {\"a\": \"{no}\"} y {\"b\": 2} {bad}"))
            .expect("no error");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].get(&Key::str("a")), Some(&Value::str("{no}")));
    }

    #[test]
    fn strings_dedupe_and_include_the_repair() {
        let found = structured_json_strings(&text("```json\n{\"x\": 1}\n```")).expect("no error");
        let found: Vec<String> = found.iter().map(ToString::to_string).collect();
        assert!(found.contains(&"{\"x\": 1}".to_string()));
        assert_eq!(found.iter().filter(|c| *c == "{\"x\": 1}").count(), 1);
    }

    #[test]
    fn strict_parse_reports_the_decode_error() {
        let error = parse_complete_json(&text("not json"), DEFAULT_MAX_DEPTH).expect_err("refused");
        assert_eq!(
            error.message(),
            "failed to parse JSON: Expecting value: line 1 column 1 (char 0)"
        );
        let error = parse_complete_json(&text("[1]"), DEFAULT_MAX_DEPTH).expect_err("refused");
        assert_eq!(error.message(), "expected JSON object, got list");
    }
}
