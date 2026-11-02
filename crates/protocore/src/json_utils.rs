// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Defensive JSON parsing and streaming utilities.
//!
//! Behind the pin: this is still the translation of protocore/json_utils.py at
//! 2.0.0a3 (`c326b1a`), and its tests check that version. The rc area
//! brings it up to `export/UPSTREAM` (see `legacy-a3/INVENTORY.md`).

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

use crate::constants::{MAX_DATA_NESTING_DEPTH, MAX_STRUCTURED_JSON_CHARS};

/// The spans a model's own thinking arrives in, and the fence it wraps a
/// document in. Each is stated once so both sides compile the same text.
pub const THINK_TAG_PATTERN: &str = r"<think(?:ing)?>[\s\S]*?</think(?:ing)?>";
pub const THINK_TAG_UNCLOSED_PATTERN: &str = r"<think(?:ing)?>[\s\S]*$";
pub const JSON_FENCE_PATTERN: &str = r"```(?:json|javascript|js)?\s*([\s\S]*?)```";

static THINK_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){THINK_TAG_PATTERN}")).expect("think tag"));
static THINK_TAG_UNCLOSED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){THINK_TAG_UNCLOSED_PATTERN}")).expect("unclosed think")
});

static JSON_FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){JSON_FENCE_PATTERN}")).expect("json fence"));
static DANGLING_KEY_BEFORE_CLOSER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(,\s*)?"[^"\\]*(?:\\.[^"\\]*)*"\s*:\s*([}\]])"#).expect("dangling closer")
});
static DANGLING_KEY_AT_END_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(,\s*)?"[^"\\]*(?:\\.[^"\\]*)*"\s*:\s*$"#).expect("dangling end")
});
static TRAILING_COMMA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r",\s*([}\]])").expect("trailing comma"));

/// Raised when defensive parsing cannot recover any JSON value.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct OutputParserException(pub String);

/// Raised when a payload nests deeper than the parser will walk.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct JSONNestingDepthExceeded(pub String);

impl From<JSONNestingDepthExceeded> for OutputParserException {
    fn from(value: JSONNestingDepthExceeded) -> Self {
        OutputParserException(value.0)
    }
}

pub fn exceeds_nesting_depth(text: &str, max_depth: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escape = false;
    for char in text.chars() {
        if in_string {
            if escape {
                escape = false;
            } else if char == '\\' {
                escape = true;
            } else if char == '"' {
                in_string = false;
            }
            continue;
        }
        if char == '"' {
            in_string = true;
        } else if char == '{' || char == '[' {
            depth += 1;
            if depth > max_depth {
                return true;
            }
        } else if (char == '}' || char == ']') && depth > 0 {
            depth -= 1;
        }
    }
    false
}

pub fn reject_deep_nesting(text: &str, max_depth: usize) -> Result<(), JSONNestingDepthExceeded> {
    if exceeds_nesting_depth(text, max_depth) {
        return Err(JSONNestingDepthExceeded(format!(
            "json nesting exceeds {max_depth} levels — refusing to parse; \
             a document this deep would exhaust the interpreter stack in the \
             JSON scanner rather than fail as invalid input"
        )));
    }
    Ok(())
}

/// Remove `<thinking>` / `<think>` spans and a `Thinking Process:` prefix.
fn strip_thinking_process_prefix(text: &str) -> String {
    let trimmed = text.trim_start();
    if !trimmed
        .to_ascii_lowercase()
        .starts_with("thinking process:")
    {
        return text.to_string();
    }
    let rest = &trimmed["thinking process:".len()..];
    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '\n' {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], ' ' | '\t' | '\r') {
                j += 1;
            }
            if j < chars.len() && chars[j] == '\n' {
                let remainder: String = chars[j + 1..].iter().collect();
                let rem = remainder.trim_start();
                if rem.starts_with('{') || rem.starts_with('[') {
                    return rem.to_string();
                }
            }
        }
        i += 1;
    }
    text.to_string()
}

pub fn strip_thinking(text: &str) -> String {
    let text = THINK_TAG_RE.replace_all(text, "");
    let text = THINK_TAG_UNCLOSED_RE.replace_all(&text, "");
    strip_thinking_process_prefix(&text)
}

/// Backward-compat alias matching the upstream name.
pub fn strip_thinking_tokens(text: &str) -> String {
    strip_thinking(text)
}

/// Extract text from a generation-shaped object (string / `.text` / dict).
pub fn coerce_generation_text_from_str(generation: &str) -> String {
    generation.to_string()
}

fn parse_python_literal(candidate: &str) -> Result<Value, OutputParserException> {
    let mut jsonish = String::with_capacity(candidate.len());
    let mut chars = candidate.chars().peekable();
    let mut in_string = false;
    let mut string_delim = '"';
    let mut escape = false;
    while let Some(ch) = chars.next() {
        if in_string {
            if escape {
                jsonish.push(ch);
                escape = false;
                continue;
            }
            if ch == '\\' {
                jsonish.push(ch);
                escape = true;
                continue;
            }
            if ch == string_delim {
                jsonish.push('"');
                in_string = false;
                continue;
            }
            if ch == '"' {
                jsonish.push_str("\\\"");
                continue;
            }
            jsonish.push(ch);
            continue;
        }
        match ch {
            '\'' | '"' => {
                in_string = true;
                string_delim = ch;
                jsonish.push('"');
            }
            'T' if matches!(chars.peek(), Some('r')) => {
                let rest: String = std::iter::once(ch).chain(chars.by_ref()).take(4).collect();
                if rest == "True" {
                    jsonish.push_str("true");
                } else {
                    jsonish.push_str(&rest);
                }
            }
            'F' if matches!(chars.peek(), Some('a')) => {
                let rest: String = std::iter::once(ch).chain(chars.by_ref()).take(5).collect();
                if rest == "False" {
                    jsonish.push_str("false");
                } else {
                    jsonish.push_str(&rest);
                }
            }
            'N' if matches!(chars.peek(), Some('o')) => {
                let rest: String = std::iter::once(ch).chain(chars.by_ref()).take(4).collect();
                if rest == "None" {
                    jsonish.push_str("null");
                } else {
                    jsonish.push_str(&rest);
                }
            }
            _ => jsonish.push(ch),
        }
    }
    read_json(&jsonish).map_err(|_| OutputParserException("invalid_json_output".into()))
}

/// Read one JSON document, without the library's own nesting cap.
///
/// The scanner it wraps refuses at a fixed depth of its own, well under the
/// bound this module publishes, so a document the bound admits was being
/// refused as invalid rather than parsed. The depth this module enforces is
/// checked before the read reaches here, so lifting the library's cap does not
/// widen what is accepted — it just stops a second, unpublished bound from
/// deciding first.
fn read_json(text: &str) -> Result<Value, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_str(text);
    deserializer.disable_recursion_limit();
    let value = Value::deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

pub fn parse_any(candidate: &str, max_depth: usize) -> Result<Value, OutputParserException> {
    reject_deep_nesting(candidate, max_depth)?;
    match read_json(candidate) {
        Ok(value) => Ok(value),
        Err(_) => {
            let stripped = candidate.trim();
            if !(stripped.starts_with('{') || stripped.starts_with('['))
                || !(stripped.ends_with('}') || stripped.ends_with(']'))
            {
                return Err(OutputParserException("invalid_json_output".into()));
            }
            let parsed = parse_python_literal(candidate)?;
            match parsed {
                Value::Object(_)
                | Value::Array(_)
                | Value::String(_)
                | Value::Number(_)
                | Value::Bool(_)
                | Value::Null => Ok(parsed),
            }
        }
    }
}

pub fn extract_json_slice(text: &str, max_depth: usize) -> Result<String, OutputParserException> {
    let stripped = text.trim();
    if stripped.is_empty() {
        return Err(OutputParserException("empty_output".into()));
    }
    match parse_any(stripped, max_depth) {
        Ok(_) => return Ok(stripped.to_string()),
        Err(OutputParserException(msg)) if msg.starts_with("json nesting exceeds") => {
            return Err(OutputParserException(msg));
        }
        Err(_) => {}
    }

    let start_obj = stripped.find('{');
    let start_arr = stripped.find('[');
    let start = match (start_obj, start_arr) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return Err(OutputParserException("no_json_found".into())),
    };
    let candidate = &stripped[start..];

    let mut in_string = false;
    let mut escape = false;
    let mut stack: Vec<char> = Vec::new();
    for (idx, char) in candidate.char_indices() {
        if in_string {
            if escape {
                escape = false;
                continue;
            }
            if char == '\\' {
                escape = true;
                continue;
            }
            if char == '"' {
                in_string = false;
            }
            continue;
        }
        if char == '"' {
            in_string = true;
        } else if char == '{' {
            stack.push('}');
        } else if char == '[' {
            stack.push(']');
        } else if char == '}' || char == ']' {
            if stack.last() == Some(&char) {
                stack.pop();
                if stack.is_empty() {
                    return Ok(candidate[..=idx].to_string());
                }
            }
        }
    }
    Ok(candidate.to_string())
}

/// Parse a JSON value (object, array, scalar) with lenient extraction.
pub fn parse_complete_json_any(
    text: &str,
    max_depth: usize,
) -> Result<Value, OutputParserException> {
    if text.len() > MAX_STRUCTURED_JSON_CHARS {
        return Err(OutputParserException(format!(
            "input exceeds MAX_STRUCTURED_JSON_CHARS ({MAX_STRUCTURED_JSON_CHARS})"
        )));
    }
    let prepared = strip_thinking(text);
    let prepared = prepared.trim();
    if prepared.is_empty() {
        return Err(OutputParserException("empty_output".into()));
    }
    let candidate = extract_json_slice(prepared, max_depth)?;
    parse_any(&candidate, max_depth)
}

/// Parse a string that should be a complete JSON object.
pub fn parse_complete_json(
    text: &str,
    max_depth: usize,
) -> Result<serde_json::Map<String, Value>, OutputParserException> {
    if text.len() > MAX_STRUCTURED_JSON_CHARS {
        return Err(OutputParserException(format!(
            "input exceeds MAX_STRUCTURED_JSON_CHARS ({MAX_STRUCTURED_JSON_CHARS})"
        )));
    }
    let cleaned = strip_thinking(text);
    let cleaned = cleaned.trim();
    reject_deep_nesting(cleaned, max_depth)?;
    let result: Value = read_json(cleaned)
        .map_err(|e| OutputParserException(format!("failed to parse JSON: {e}")))?;
    match result {
        Value::Object(map) => Ok(map),
        other => Err(OutputParserException(format!(
            "expected JSON object, got {}",
            json_type_name(&other)
        ))),
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Return true when `text` is already a standalone strict JSON value.
pub fn is_strict_json_text(text: &str, max_depth: usize) -> bool {
    let stripped = text.trim();
    if stripped.is_empty() {
        return false;
    }
    if exceeds_nesting_depth(stripped, max_depth) {
        return false;
    }
    read_json(stripped).is_ok()
}

/// Extract candidate JSON objects embedded in larger text output.
pub fn structured_json_candidates(text: &str) -> Vec<serde_json::Map<String, Value>> {
    if text.len() > MAX_STRUCTURED_JSON_CHARS {
        return Vec::new();
    }
    let cleaned = strip_thinking(text);
    let mut candidates = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escape = false;
    let bytes = cleaned.as_bytes();
    let mut i = 0usize;
    while i < cleaned.len() {
        let ch = bytes[i] as char;
        let char_len = cleaned[i..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        if escape {
            escape = false;
            i += char_len;
            continue;
        }
        if ch == '\\' {
            escape = true;
            i += char_len;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            i += char_len;
            continue;
        }
        if in_string {
            i += char_len;
            continue;
        }
        if ch == '{' {
            if depth == 0 {
                start = Some(i);
            }
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                if let Some(s) = start {
                    let fragment = &cleaned[s..=i];
                    if !exceeds_nesting_depth(fragment, MAX_DATA_NESTING_DEPTH) {
                        if let Ok(Value::Object(map)) = read_json(fragment) {
                            candidates.push(map);
                        }
                    }
                }
                start = None;
            }
        }
        i += char_len;
    }
    candidates
}

/// Best-effort raw JSON candidate strings from mixed text.
pub fn structured_json_strings(raw_text: &str) -> Vec<String> {
    if raw_text.len() > MAX_STRUCTURED_JSON_CHARS {
        return Vec::new();
    }
    let text = strip_thinking(raw_text);
    let text = text.trim();
    let mut candidates: Vec<String> = Vec::new();
    if !text.is_empty() {
        candidates.push(text.to_string());
    }
    for caps in JSON_FENCE_RE.captures_iter(text) {
        if let Some(inner) = caps.get(1) {
            let inner = inner.as_str().trim();
            if !inner.is_empty() {
                candidates.push(inner.to_string());
            }
        }
    }
    if text.starts_with("```") && text.ends_with("```") {
        let mut inner = text[3..text.len() - 3].trim().to_string();
        if let Some(first_newline) = inner.find('\n') {
            let language = inner[..first_newline].trim().to_ascii_lowercase();
            if matches!(language.as_str(), "json" | "javascript" | "js") {
                inner = inner[first_newline + 1..].trim().to_string();
            }
        } else if inner.to_ascii_lowercase().starts_with("json") {
            inner = inner[4..].trim().to_string();
        }
        if !inner.is_empty() {
            candidates.push(inner);
        }
    }
    if let (Some(first_obj), Some(last_obj)) = (text.find('{'), text.rfind('}')) {
        if first_obj < last_obj {
            candidates.push(text[first_obj..=last_obj].trim().to_string());
        }
    }
    if let (Some(first_arr), Some(last_arr)) = (text.find('['), text.rfind(']')) {
        if first_arr < last_arr {
            candidates.push(text[first_arr..=last_arr].trim().to_string());
        }
    }
    let partial = PartialJSONParser::new(MAX_DATA_NESTING_DEPTH);
    if let Some(parsed) = partial.parse(text) {
        if let Ok(dumped) = serde_json::to_string(&parsed) {
            candidates.push(dumped);
        }
    }
    let mut unique = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for candidate in candidates {
        if seen.insert(candidate.clone()) {
            unique.push(candidate);
        }
    }
    unique
}

/// Best-effort parser for partially generated JSON.
#[derive(Debug, Clone)]
pub struct PartialJSONParser {
    pub max_depth: usize,
}

impl PartialJSONParser {
    pub fn new(max_depth: usize) -> Self {
        Self { max_depth }
    }

    pub fn parse(&self, text: &str) -> Option<Value> {
        self.parse_with_flag(text).0
    }

    pub fn parse_with_flag(&self, text: &str) -> (Option<Value>, bool) {
        let prepared = strip_thinking(text);
        let prepared = prepared.trim();
        if prepared.is_empty() {
            return (None, false);
        }
        if let Err(_) = reject_deep_nesting(prepared, self.max_depth) {
            // Upstream raises JSONNestingDepthExceeded; callers of parse()
            // that don't catch it will see the error. parse() used from
            // structured_json_strings swallows via Option. Match upstream
            // parse_with_flag which calls _reject_deep_nesting (raises).
            // For native Option API we treat it as unparseable here and
            // expose try_parse_with_flag for raising.
            return (None, false);
        }
        match parse_complete_json_any(prepared, self.max_depth) {
            Ok(value) => (Some(value), false),
            Err(_) => match self.repair(prepared) {
                Ok(repaired) => match parse_any(&repaired, self.max_depth) {
                    Ok(value) => (Some(value), true),
                    Err(_) => (None, false),
                },
                Err(_) => (None, false),
            },
        }
    }

    /// Like `parse_with_flag` but surfaces a depth error as `Err`.
    pub fn try_parse_with_flag(
        &self,
        text: &str,
    ) -> Result<(Option<Value>, bool), JSONNestingDepthExceeded> {
        let prepared = strip_thinking(text);
        let prepared = prepared.trim();
        if prepared.is_empty() {
            return Ok((None, false));
        }
        reject_deep_nesting(prepared, self.max_depth)?;
        Ok(self.parse_with_flag(text))
    }

    pub fn repair(&self, text: &str) -> Result<String, OutputParserException> {
        let source = extract_json_slice(&strip_thinking(text), self.max_depth)?;
        let mut started = false;
        let mut in_string = false;
        let mut escape = false;
        let mut stack: Vec<char> = Vec::new();
        let mut out = String::new();
        for char in source.chars() {
            if !started {
                if char != '{' && char != '[' {
                    continue;
                }
                started = true;
            }
            out.push(char);
            if in_string {
                if escape {
                    escape = false;
                    continue;
                }
                if char == '\\' {
                    escape = true;
                    continue;
                }
                if char == '"' {
                    in_string = false;
                }
                continue;
            }
            if char == '"' {
                in_string = true;
            } else if char == '{' {
                stack.push('}');
            } else if char == '[' {
                stack.push(']');
            } else if char == '}' || char == ']' {
                if stack.last() == Some(&char) {
                    stack.pop();
                }
            }
        }
        let mut repaired = out.trim().to_string();
        repaired = self.cleanup_dangling_tokens(&repaired);
        if in_string {
            repaired.push('"');
        }
        while let Some(closer) = stack.pop() {
            repaired.push(closer);
        }
        Ok(self.cleanup_dangling_tokens(&repaired))
    }

    pub fn cleanup_dangling_tokens(&self, candidate: &str) -> String {
        let mut cleaned = candidate.to_string();
        let mut previous = String::new();
        while previous != cleaned {
            previous = cleaned.clone();
            cleaned = TRAILING_COMMA_RE.replace_all(&cleaned, "$1").into_owned();
            cleaned = DANGLING_KEY_BEFORE_CLOSER_RE
                .replace_all(&cleaned, "$2")
                .into_owned();
            cleaned = DANGLING_KEY_AT_END_RE
                .replace_all(&cleaned, "")
                .into_owned();
            cleaned = cleaned.trim_end().to_string();
        }
        cleaned
    }
}

impl Default for PartialJSONParser {
    fn default() -> Self {
        Self::new(MAX_DATA_NESTING_DEPTH)
    }
}

/// Stateful parser that consumes char chunks and emits the first complete JSON value.
#[derive(Debug, Clone)]
pub struct StreamingJSONParser {
    pub max_depth: usize,
    pub buffer: String,
    pub depth: i32,
    pub in_string: bool,
    pub escape: bool,
    pub started: bool,
}

impl StreamingJSONParser {
    pub fn new(max_depth: usize) -> Self {
        Self {
            max_depth,
            buffer: String::new(),
            depth: 0,
            in_string: false,
            escape: false,
            started: false,
        }
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
        self.depth = 0;
        self.in_string = false;
        self.escape = false;
        self.started = false;
    }

    pub fn buffer_text(&self) -> &str {
        &self.buffer
    }

    pub fn consume(&mut self, chunk: &str) -> Result<Option<Value>, JSONNestingDepthExceeded> {
        for char in chunk.chars() {
            if let Some(parsed) = self.consume_char(char)? {
                return Ok(Some(parsed));
            }
        }
        Ok(None)
    }

    pub fn consume_char(&mut self, char: char) -> Result<Option<Value>, JSONNestingDepthExceeded> {
        if !self.started {
            if char != '{' && char != '[' {
                return Ok(None);
            }
            self.started = true;
        }
        self.buffer.push(char);
        if self.in_string {
            if self.escape {
                self.escape = false;
                return Ok(None);
            }
            if char == '\\' {
                self.escape = true;
                return Ok(None);
            }
            if char == '"' {
                self.in_string = false;
            }
            return Ok(None);
        }
        if char == '"' {
            self.in_string = true;
            return Ok(None);
        }
        if char == '{' || char == '[' {
            self.depth += 1;
            if self.depth as usize > self.max_depth {
                self.reset();
                return Err(JSONNestingDepthExceeded(format!(
                    "json nesting exceeds {} levels in the streamed payload — parser state reset",
                    self.max_depth
                )));
            }
            return Ok(None);
        }
        if char == '}' || char == ']' {
            self.depth -= 1;
            if self.depth == 0 {
                let candidate = self.buffer.trim().to_string();
                match parse_any(&candidate, self.max_depth) {
                    Ok(parsed) => {
                        self.reset();
                        return Ok(Some(parsed));
                    }
                    Err(_) => return Ok(None),
                }
            }
        }
        Ok(None)
    }
}

impl Default for StreamingJSONParser {
    fn default() -> Self {
        Self::new(MAX_DATA_NESTING_DEPTH)
    }
}

/// Streaming parser with partial-repair fallback during generation.
#[derive(Debug, Clone)]
pub struct RobustStreamingJSONParser {
    pub streaming: StreamingJSONParser,
    pub partial: PartialJSONParser,
    pub last_partial_fingerprint: Option<String>,
    pub last_complete: Option<Value>,
}

impl RobustStreamingJSONParser {
    pub fn new(max_depth: usize) -> Self {
        Self {
            streaming: StreamingJSONParser::new(max_depth),
            partial: PartialJSONParser::new(max_depth),
            last_partial_fingerprint: None,
            last_complete: None,
        }
    }

    pub fn consume(
        &mut self,
        chunk: &str,
        emit_partial: bool,
    ) -> Result<Option<Value>, JSONNestingDepthExceeded> {
        if let Some(complete) = self.streaming.consume(chunk)? {
            self.last_complete = Some(complete.clone());
            self.last_partial_fingerprint = None;
            return Ok(Some(complete));
        }
        if !emit_partial {
            return Ok(None);
        }
        let Some(partial) = self.partial.parse(self.streaming.buffer_text()) else {
            return Ok(None);
        };
        match serde_json::to_string(&canonical_fingerprint(&partial)) {
            Ok(fingerprint) => {
                if Some(&fingerprint) == self.last_partial_fingerprint.as_ref() {
                    return Ok(None);
                }
                self.last_partial_fingerprint = Some(fingerprint);
                Ok(Some(partial))
            }
            Err(_) => Ok(Some(partial)),
        }
    }

    pub fn finalize(&mut self, raw_fallback: &str) -> Result<Value, OutputParserException> {
        if let Some(complete) = &self.last_complete {
            return Ok(complete.clone());
        }
        let candidate = if self.streaming.buffer_text().is_empty() {
            raw_fallback
        } else {
            self.streaming.buffer_text()
        };
        self.partial
            .parse(candidate)
            .ok_or_else(|| OutputParserException("stream_parse_failed".into()))
    }
}

impl Default for RobustStreamingJSONParser {
    fn default() -> Self {
        Self::new(MAX_DATA_NESTING_DEPTH)
    }
}

fn canonical_fingerprint(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                if let Some(v) = map.get(&k) {
                    out.insert(k, canonical_fingerprint(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical_fingerprint).collect()),
        other => other.clone(),
    }
}

pub fn escape_json_pointer_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Compute a lightweight RFC6902-style diff between JSON values.
pub fn json_diff(old: &Value, new: &Value, path: &str) -> Vec<Value> {
    if std::mem::discriminant(old) != std::mem::discriminant(new)
        && !(matches!(old, Value::Number(_)) && matches!(new, Value::Number(_)))
        && !(old.is_object() && new.is_object())
        && !(old.is_array() && new.is_array())
    {
        return vec![
            serde_json::json!({"op": "replace", "path": if path.is_empty() { "/".to_string() } else { path.to_string() }, "value": new}),
        ];
    }
    // Python `type(old) is not type(new)` — bool vs int, etc. serde_json numbers are one type.
    match (old, new) {
        (Value::Object(old_map), Value::Object(new_map)) => {
            let mut patches = Vec::new();
            for key in old_map.keys() {
                if !new_map.contains_key(key) {
                    let escaped = escape_json_pointer_token(key);
                    patches.push(serde_json::json!({
                        "op": "remove",
                        "path": format!("{path}/{escaped}")
                    }));
                }
            }
            for key in new_map.keys() {
                if !old_map.contains_key(key) {
                    let escaped = escape_json_pointer_token(key);
                    patches.push(serde_json::json!({
                        "op": "add",
                        "path": format!("{path}/{escaped}"),
                        "value": new_map[key]
                    }));
                }
            }
            for key in old_map.keys() {
                if let Some(new_v) = new_map.get(key) {
                    let escaped = escape_json_pointer_token(key);
                    patches.extend(json_diff(
                        &old_map[key],
                        new_v,
                        &format!("{path}/{escaped}"),
                    ));
                }
            }
            patches
        }
        (Value::Array(old_arr), Value::Array(new_arr)) => {
            if old_arr != new_arr {
                vec![serde_json::json!({
                    "op": "replace",
                    "path": if path.is_empty() { "/".to_string() } else { path.to_string() },
                    "value": new
                })]
            } else {
                Vec::new()
            }
        }
        _ => {
            if old != new {
                vec![serde_json::json!({
                    "op": "replace",
                    "path": if path.is_empty() { "/".to_string() } else { path.to_string() },
                    "value": new
                })]
            } else {
                Vec::new()
            }
        }
    }
}

/// Validate parsed JSON against a schema callback (used by JsonOutputParser).
pub fn validate_parsed<F>(data: Value, validate: Option<F>) -> Result<Value, OutputParserException>
where
    F: Fn(Value) -> Result<Value, String>,
{
    match validate {
        None => Ok(data),
        Some(func) => func(data)
            .map_err(|exc| OutputParserException(format!("pydantic_validation_failed:{exc}"))),
    }
}

// ---------------------------------------------------------------------------
// writing a value back out
// ---------------------------------------------------------------------------

/// How a value is laid out on the way back to text.
///
/// The reference encoder takes these four as keyword arguments and every
/// caller in the runtime picks a different combination, so they are stated
/// together rather than baked into one function per combination. Two of them
/// are load bearing wherever the result is compared or hashed: sorted keys
/// make two processes that built the same content in different orders agree,
/// and the ASCII escape decides whether a Cyrillic argument is bytes or
/// `\uXXXX` escapes in the text that gets fingerprinted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DumpStyle {
    pub sort_keys: bool,
    pub ensure_ascii: bool,
    pub item_separator: &'static str,
    pub key_separator: &'static str,
}

impl Default for DumpStyle {
    /// The reference default: spaced separators, ASCII escapes, source order.
    fn default() -> Self {
        Self {
            sort_keys: false,
            ensure_ascii: true,
            item_separator: ", ",
            key_separator: ": ",
        }
    }
}

impl DumpStyle {
    /// No padding between items — the form a fingerprint is built from.
    pub const fn compact() -> Self {
        Self {
            sort_keys: false,
            ensure_ascii: true,
            item_separator: ",",
            key_separator: ":",
        }
    }

    pub const fn sorted(mut self) -> Self {
        self.sort_keys = true;
        self
    }

    /// Leave non-ASCII as the characters it already is.
    pub const fn utf8(mut self) -> Self {
        self.ensure_ascii = false;
        self
    }
}

/// Render a number the way the reference renders it.
///
/// An integral float keeps its `.0`, a non-finite one is spelled out, and
/// everything else takes the shortest form that reads back to the same value.
fn write_number(out: &mut String, number: &serde_json::Number) {
    if let Some(int) = number.as_i64() {
        out.push_str(&int.to_string());
        return;
    }
    if let Some(uint) = number.as_u64() {
        out.push_str(&uint.to_string());
        return;
    }
    let float = number.as_f64().unwrap_or(f64::NAN);
    if float.is_nan() {
        out.push_str("NaN");
    } else if float.is_infinite() {
        out.push_str(if float > 0.0 { "Infinity" } else { "-Infinity" });
    } else if float == float.trunc() && float.abs() < 1e16 {
        out.push_str(&format!("{float:.1}"));
    } else {
        out.push_str(&format!("{float}"));
    }
}

/// Escape one string the way the reference escapes it.
fn write_string(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ensure_ascii && (c as u32) > 0x7e => {
                let code = c as u32;
                if code > 0xFFFF {
                    // Outside the basic plane the reference writes the pair.
                    let adjusted = code - 0x1_0000;
                    let high = 0xD800 + (adjusted >> 10);
                    let low = 0xDC00 + (adjusted & 0x3FF);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                } else {
                    out.push_str(&format!("\\u{code:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_value(out: &mut String, value: &Value, style: &DumpStyle) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => write_number(out, number),
        Value::String(text) => write_string(out, text, style.ensure_ascii),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(style.item_separator);
                }
                write_value(out, item, style);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            if style.sort_keys {
                keys.sort();
            }
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push_str(style.item_separator);
                }
                write_string(out, key, style.ensure_ascii);
                out.push_str(style.key_separator);
                write_value(out, &map[key], style);
            }
            out.push('}');
        }
    }
}

/// Encode a value as text, laid out by `style`.
pub fn dumps(value: &Value, style: &DumpStyle) -> String {
    let mut out = String::new();
    write_value(&mut out, value, style);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_thinking_basic() {
        assert_eq!(
            strip_thinking("before <thinking>hidden</thinking> after"),
            "before  after"
        );
        assert_eq!(strip_thinking("<think>foo</think>bar"), "bar");
        assert_eq!(strip_thinking_tokens("<think>x</think>y"), "y");
    }

    #[test]
    fn parse_object_and_reject_array() {
        let map = parse_complete_json(r#"<thinking>r</thinking>{"a": 1}"#, MAX_DATA_NESTING_DEPTH)
            .unwrap();
        assert_eq!(map.get("a").and_then(Value::as_i64), Some(1));
        assert!(parse_complete_json(r#"["a", "b"]"#, MAX_DATA_NESTING_DEPTH).is_err());
    }

    #[test]
    fn parse_any_single_quoted() {
        let v = parse_complete_json_any("{'a': 1}", MAX_DATA_NESTING_DEPTH).unwrap();
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn strict_json_predicate() {
        assert!(is_strict_json_text(r#"{"a": 1}"#, MAX_DATA_NESTING_DEPTH));
        assert!(is_strict_json_text("42", MAX_DATA_NESTING_DEPTH));
        assert!(!is_strict_json_text("not json", MAX_DATA_NESTING_DEPTH));
        assert!(!is_strict_json_text("", MAX_DATA_NESTING_DEPTH));
    }

    #[test]
    fn candidates_extract_multiple() {
        let cands = structured_json_candidates(r#"prefix {"a": 1} middle {"b": 2} suffix"#);
        assert!(
            cands
                .iter()
                .any(|m| m.get("a").and_then(Value::as_i64) == Some(1))
        );
        assert!(
            cands
                .iter()
                .any(|m| m.get("b").and_then(Value::as_i64) == Some(2))
        );
    }

    #[test]
    fn partial_repair_truncated() {
        let parser = PartialJSONParser::default();
        let (result, repaired) = parser.parse_with_flag(r#"{"a": 1, "b": "incomp"#);
        assert!(result.is_some());
        assert!(repaired);
        assert_eq!(result.unwrap()["a"], 1);
    }

    #[test]
    fn streaming_chunked() {
        let mut parser = StreamingJSONParser::default();
        assert!(parser.consume(r#"{"a":"#).unwrap().is_none());
        assert!(parser.consume(r#" 1, "b":"#).unwrap().is_none());
        assert!(parser.consume(" [1, 2]").unwrap().is_none());
        let done = parser.consume("}").unwrap().unwrap();
        assert_eq!(done["a"], 1);
        assert_eq!(done["b"], serde_json::json!([1, 2]));
    }

    #[test]
    fn dumps_sorts_keys_and_escapes_non_ascii() {
        let value = serde_json::json!({"b": 1, "a": "\u{43f}\u{440}\u{438}"});
        let text = dumps(&value, &DumpStyle::compact().sorted());
        assert_eq!(text, r#"{"a":"\u043f\u0440\u0438","b":1}"#);
    }

    #[test]
    fn dumps_keeps_utf8_when_asked() {
        let value = serde_json::json!({"a": "\u{43f}"});
        let text = dumps(&value, &DumpStyle::compact().utf8());
        assert_eq!(text, "{\"a\":\"\u{43f}\"}");
    }

    #[test]
    fn dumps_uses_the_spaced_separators_by_default() {
        let value = serde_json::json!({"a": [1, 2]});
        assert_eq!(dumps(&value, &DumpStyle::default()), r#"{"a": [1, 2]}"#);
    }

    #[test]
    fn dumps_writes_an_integral_float_with_its_point() {
        let value = serde_json::json!({"a": 1.0_f64});
        assert_eq!(dumps(&value, &DumpStyle::compact()), r#"{"a":1.0}"#);
    }

    #[test]
    fn dumps_writes_a_surrogate_pair_outside_the_basic_plane() {
        let value = Value::String("\u{1F600}".to_string());
        assert_eq!(dumps(&value, &DumpStyle::compact()), r#""\ud83d\ude00""#);
    }

    #[test]
    fn json_diff_special_chars() {
        let patches = json_diff(
            &serde_json::json!({"a/b": 1, "c~d": 2}),
            &serde_json::json!({"a/b": 9, "c~d": 2}),
            "",
        );
        let paths: Vec<String> = patches
            .iter()
            .filter_map(|p| p.get("path").and_then(Value::as_str).map(str::to_string))
            .collect();
        assert!(paths.iter().any(|p| p == "/a~1b"));
    }
}
