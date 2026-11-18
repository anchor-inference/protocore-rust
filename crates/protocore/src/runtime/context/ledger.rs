// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/ledger.py @ 5e0f073.
//!
//! The compaction ledger: facts that leave the window are carried by code.
//! Whenever compaction takes something out of the window, the same pass
//! records the operator's words verbatim, the files touched by role, values
//! of recognisable shape, failed calls, and the latest plan and questions.
//! The ledger is one user-role message tagged [`LEDGER_METADATA_KEY`] that
//! holds its structured state in that metadata and is rebuilt on every pass.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use fancy_regex::Regex;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use crate::contracts::types::{
    COMPACTION_LEDGER_METADATA_KEY, ContentBlock, Message, MessageRole,
    OPERATOR_WORDS_METADATA_KEY, TextBlock, ToolResultBlock, ToolUseBlock,
};
use crate::json_utils::{DumpOptions, dumps_serde, loads_lenient};
use crate::prompts::env::py_isspace;
use crate::runtime::context::carrier::py_split_join;
use crate::runtime::result_eviction::py_splitlines;
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::tool_arguments::string_argument;
use crate::runtime::wire_format::{is_compacted_placeholder, py_strip};

/// On the ledger message: its structured state (`LEDGER_METADATA_KEY`).
pub const LEDGER_METADATA_KEY: &str = COMPACTION_LEDGER_METADATA_KEY;

/// The ledger message's opening tag (`_OPEN_TAG`).
pub const OPEN_TAG: &str = "<compaction-ledger>";
/// The ledger message's closing tag (`_CLOSE_TAG`).
pub const CLOSE_TAG: &str = "</compaction-ledger>";

/// How many operator quotes the state keeps (`_MAX_OPERATOR`).
pub const MAX_OPERATOR: usize = 40;
/// How many files the state keeps (`_MAX_FILES`).
pub const MAX_FILES: usize = 120;
/// How many identifiers the state keeps (`_MAX_IDENTIFIERS`).
pub const MAX_IDENTIFIERS: usize = 600;
/// How many error lines the state keeps (`_MAX_ERRORS`).
pub const MAX_ERRORS: usize = 40;
/// How many open items the state keeps (`_MAX_OPEN`).
pub const MAX_OPEN: usize = 30;
/// The least room worth spending on the head of a cut quote (`_OPERATOR_CUT_MIN_TOKENS`).
pub const OPERATOR_CUT_MIN_TOKENS: i64 = 48;
/// Where a quote's full text is when no copy was kept (`_TRANSCRIPT_SOURCE`).
pub const TRANSCRIPT_SOURCE: &str = "the session transcript";
/// The longest error line kept (`_ERROR_LINE_MAX_CHARS`).
pub const ERROR_LINE_MAX_CHARS: usize = 240;
/// The longest open item kept (`_OPEN_ITEM_MAX_CHARS`).
pub const OPEN_ITEM_MAX_CHARS: usize = 400;
/// The longest identifier kept (`_IDENTIFIER_MAX_CHARS`).
pub const IDENTIFIER_MAX_CHARS: usize = 200;
const IDENTIFIER_MIN_CHARS: usize = 3;
/// How many distinct lines a tool output gives the ledger (`_DISTINCT_LINES_READ`).
pub const DISTINCT_LINES_READ: usize = 24;
/// The widest window kept around a value (`_CONTEXT_MAX_CHARS`).
pub const CONTEXT_MAX_CHARS: usize = 120;
const NOISE_YEAR_FIRST: i64 = 1900;
const NOISE_YEAR_LAST: i64 = 2100;
const ID_MIN_CHARS: usize = 5;
const PATH_MIN_SLASHES: usize = 2;

/// Rank of a source: lower survives longer when the budget is short.
pub const RANK_OPERATOR: i64 = 0;
/// Rank of what the model or a tool stated.
pub const RANK_STATED: i64 = 1;
/// Rank of what only a tool call's arguments carried.
pub const RANK_CALL: i64 = 2;

/// The shapes of an identifier in Python's dialect: kind, pattern, and
/// whether a tool output is read for it too (`_SHAPES`).
pub const SHAPE_SOURCES: [(&str, &str, bool); 12] = [
    ("url", r#"\bhttps?://[^\s'\"<>)\]}`,]+"#, true),
    (
        "uuid",
        r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        true,
    ),
    (
        "host:port",
        r"\b(?:\d{1,3}(?:\.\d{1,3}){3}|[A-Za-z][A-Za-z0-9.-]*):\d{2,5}\b",
        true,
    ),
    (
        "version",
        r"(?<![\w.])v\d+(?:\.\d+){1,3}(?:[-+][0-9A-Za-z.-]+)?\b|(?<![\w.])\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?\b",
        true,
    ),
    (
        "path",
        r"(?<![\w/.~-])(?:~|\.{1,2})?/(?:[\w.@+-]+/)*[\w.@+-]+",
        true,
    ),
    (
        "timestamp",
        r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2}|\s?UTC)?)?|\b\d{1,2}:\d{2}\s?UTC\b",
        false,
    ),
    (
        "hash",
        r"\b(?=[0-9a-f]*[a-f])(?=[0-9a-f]*\d)[0-9a-f]{7,64}\b",
        false,
    ),
    ("handle", r"(?<![\w@.])@[A-Za-z][\w.-]*\w", false),
    ("domain", r"\b(?:[a-z0-9-]+\.){2,}[a-z]{2,10}\b", false),
    (
        "file",
        r"(?<![\w/.-])[\w-]+(?:/[\w.@+-]+)*\.[A-Za-z][A-Za-z0-9]{0,7}\b",
        false,
    ),
    (
        "id",
        r"\b[A-Za-z][A-Za-z0-9]*(?:[-_][A-Za-z0-9]+)+\b",
        false,
    ),
    ("number", r"(?<![\w.:/-])\d{4,6}(?![\w.:/-])", false),
];

/// What a file name ends in (`_FILE_SUFFIXES`).
pub const FILE_SUFFIXES: [&str; 30] = [
    "py", "md", "json", "txt", "toml", "yaml", "yml", "ts", "tsx", "js", "jsx", "sh", "log", "cfg",
    "ini", "lock", "csv", "sql", "html", "css", "go", "rs", "java", "kt", "c", "h", "cpp", "rb",
    "php", "xml",
];

/// The argument names read as a path (`_PATH_KEYS`).
pub const PATH_KEYS: [&str; 6] = [
    "path",
    "file_path",
    "filepath",
    "file",
    "filename",
    "target",
];

/// The verb a tool's role gives a file (`_ROLE_ACTIONS`).
pub const ROLE_ACTIONS: [(ToolRole, &str); 6] = [
    (ToolRole::WritesPath, "wrote"),
    (ToolRole::AppendsPath, "appended"),
    (ToolRole::EditsPath, "edited"),
    (ToolRole::FinalizesPath, "finalized"),
    (ToolRole::ReadsPath, "read"),
    (ToolRole::SearchesWorkspace, "searched"),
];

fn shapes() -> &'static [(&'static str, Regex, bool)] {
    static SHAPES: OnceLock<Vec<(&'static str, Regex, bool)>> = OnceLock::new();
    SHAPES.get_or_init(|| {
        SHAPE_SOURCES
            .iter()
            .map(|(kind, source, in_output)| {
                (
                    *kind,
                    Regex::new(&crate::runtime::text_analysis::pyre::translate(
                        source, false,
                    ))
                    .expect("a shape compiles"),
                    *in_output,
                )
            })
            .collect()
    })
}

/// A line's shape: every number and hex run (`_SIGNATURE_RE`, Python's
/// dialect).
pub const SIGNATURE_PATTERN: &str = r"\b[0-9a-fA-F]{6,}\b|[0-9]+";

fn signature_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(SIGNATURE_PATTERN).expect("compiles"))
}

fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}

fn string_of(chars: &[char]) -> String {
    chars.iter().collect()
}

/// `str.rfind(sub)` over code points.
fn rfind_char(haystack: &[char], needle: char) -> Option<usize> {
    haystack.iter().rposition(|c| *c == needle)
}

/// `text` cut to `limit` characters at a line, else a word, boundary (`_clip`).
pub fn clip(text: &str, limit: usize) -> String {
    let text = py_strip(text);
    let all = chars(text);
    if all.len() <= limit {
        return text.to_string();
    }
    let head = &all[..limit];
    for boundary in ['\n', ' '] {
        if let Some(at) = rfind_char(head, boundary)
            && at >= limit / 2
        {
            return format!("{} …", string_of(&head[..at]).trim_end_matches(py_isspace));
        }
    }
    format!("{} …", string_of(head).trim_end_matches(py_isspace))
}

/// `str.isdigit()` of one character, as far as the crate can tell.
fn py_isdigit(c: char) -> bool {
    c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric())
}

/// Whether a value of `kind` is noise rather than an identifier (`_is_noise`).
pub fn is_noise(kind: &str, value: &str) -> bool {
    match kind {
        "number" => {
            let number = crate::runtime::wire_format::decimal_value(value).unwrap_or(0);
            (NOISE_YEAR_FIRST..=NOISE_YEAR_LAST).contains(&number)
        }
        "domain" => {
            let last = value.rsplit('.').next().unwrap_or(value);
            FILE_SUFFIXES.contains(&last)
        }
        "id" => !value.chars().any(py_isdigit) || value.chars().count() < ID_MIN_CHARS,
        "path" => {
            value.matches('/').count() < PATH_MIN_SLASHES
                && !["~/", "./", "../"].iter().any(|p| value.starts_with(p))
        }
        "file" => {
            let name = value.rsplit('/').next().unwrap_or(value);
            let suffix = value.rsplit('.').next().unwrap_or(value);
            !name.contains('.') || (!suffix.is_empty() && suffix.chars().all(py_isdigit))
        }
        _ => false,
    }
}

/// `(kind, value)` pairs of recognisable shape in `text`, in order of
/// appearance; a span taken by an earlier shape is not reported again
/// (`extract_identifiers`).
pub fn extract_identifiers(text: &str, from_tool_output: bool) -> Vec<(&'static str, String)> {
    let mut found: Vec<(usize, usize, &'static str, String)> = Vec::new();
    let mut taken: Vec<(usize, usize)> = Vec::new();
    for (kind, pattern, in_output) in shapes() {
        if from_tool_output && !in_output {
            continue;
        }
        for matched in pattern.find_iter(text) {
            let Ok(matched) = matched else {
                break;
            };
            let (start, end) = (matched.start(), matched.end());
            if taken
                .iter()
                .any(|(t_start, t_end)| start < *t_end && end > *t_start)
            {
                continue;
            }
            let value = matched
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '\'', '"']);
            let length = value.chars().count();
            if !(IDENTIFIER_MIN_CHARS..=IDENTIFIER_MAX_CHARS).contains(&length)
                || is_noise(kind, value)
            {
                continue;
            }
            taken.push((start, end));
            found.push((start, end, kind, value.to_string()));
        }
    }
    found.sort();
    found
        .into_iter()
        .map(|(_, _, kind, value)| (kind, value))
        .collect()
}

/// The lines of a tool output unlike its other lines, at most `limit`
/// (`distinct_lines`).
pub fn distinct_lines(text: &str, limit: usize) -> Vec<String> {
    distinct_lines_py(text, i64::try_from(limit).unwrap_or(i64::MAX))
}

/// [`distinct_lines`] for any Python `int`: a negative `limit` is a slice
/// from the end (`[:limit]`).
pub fn distinct_lines_py(text: &str, limit: i64) -> Vec<String> {
    let lines: Vec<&str> = py_splitlines(text)
        .into_iter()
        .map(py_strip)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() <= 1 {
        return Vec::new();
    }
    let shape = |line: &str| signature_re().replace_all(line, "#").into_owned();
    let mut shapes_seen: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let line_shapes: Vec<String> = lines.iter().map(|l| shape(l)).collect();
    for s in &line_shapes {
        *shapes_seen.entry(s.clone()).or_default() += 1;
    }
    let mut distinct: Vec<&str> = lines
        .iter()
        .zip(&line_shapes)
        .filter(|(_, s)| shapes_seen[*s] == 1)
        .map(|(l, _)| *l)
        .collect();
    if distinct.len() == lines.len() && (lines.len() as i64) > limit {
        let valued: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !extract_identifiers(l, false).is_empty())
            .collect();
        if !valued.is_empty() {
            distinct = valued;
        }
    }
    let valued: Vec<&str> = distinct
        .iter()
        .copied()
        .filter(|l| !extract_identifiers(l, false).is_empty())
        .collect();
    let rest: Vec<&str> = distinct
        .iter()
        .copied()
        .filter(|l| !valued.contains(l))
        .collect();
    let ordered: Vec<&str> = valued.into_iter().chain(rest).collect();
    let len = ordered.len() as i64;
    let end = if limit >= 0 {
        limit.min(len)
    } else {
        (len + limit).max(0)
    };
    ordered[..end as usize]
        .iter()
        .map(|line| clip(line, ERROR_LINE_MAX_CHARS))
        .collect()
}

/// `haystack.find(needle, start)` over code points.
fn find_from(haystack: &[char], needle: &[char], start: usize) -> Option<usize> {
    if needle.is_empty() {
        return (start <= haystack.len()).then_some(start);
    }
    (start..haystack.len().saturating_sub(needle.len() - 1))
        .find(|i| haystack[*i..].starts_with(needle))
}

/// The line a value stood on, cut to a window around it (`_context`).
pub fn context(line: &str, value: &str) -> String {
    let line = chars(&py_split_join(line));
    if line.len() <= CONTEXT_MAX_CHARS {
        return string_of(&line);
    }
    let value_chars = chars(value);
    let at = find_from(&line, &value_chars, 0).unwrap_or(0);
    let half = CONTEXT_MAX_CHARS.saturating_sub(value_chars.len()) / 2;
    let mut start = at.saturating_sub(half);
    let mut end = line.len().min(at + value_chars.len() + half);
    if start > 0
        && let Some(space) = find_from(&line, &[' '], start)
        && space < at
    {
        start = space + 1;
    }
    if end < line.len() {
        let from = at + value_chars.len();
        let space = if from <= end {
            line[from..end]
                .iter()
                .rposition(|c| *c == ' ')
                .map(|i| i + from)
        } else {
            None
        };
        if let Some(space) = space
            && space > 0
        {
            end = space;
        }
    }
    let body = if start <= end {
        string_of(&line[start..end])
    } else {
        String::new()
    };
    format!(
        "{}{}{}",
        if start > 0 { "… " } else { "" },
        body,
        if end < line.len() { " …" } else { "" }
    )
}

/// The verb the ledger gives a file a tool touched (`_tool_action`).
pub fn tool_action(name: &str, roles: &ToolRoleMap) -> &'static str {
    let held = roles.roles_of(Some(name));
    ROLE_ACTIONS
        .iter()
        .find(|(role, _)| held.contains(role))
        .map_or("touched", |(_, action)| action)
}

/// A call's arguments as an object; empty when they are not one
/// (`_arguments`).
pub fn arguments(block: &ToolUseBlock) -> Map<String, Value> {
    let text = if block.arguments_json.is_empty() {
        "{}"
    } else {
        &block.arguments_json
    };
    match loads_lenient(text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// The path a call names, or empty (`_path_argument`).
pub fn path_argument(arguments: &Map<String, Value>, roles: &ToolRoleMap) -> String {
    let wrapped = Value::Object(arguments.clone());
    if let Some(value) = string_argument(&wrapped, ToolArgumentSlot::Path, roles) {
        return value.to_string();
    }
    for key in PATH_KEYS {
        if let Some(Value::String(candidate)) = arguments.get(key) {
            let stripped = py_strip(candidate);
            if !stripped.is_empty() {
                return stripped.to_string();
            }
        }
    }
    String::new()
}

/// The first non-blank line of `text`, clipped (`_first_line`).
pub fn first_line(text: &str) -> String {
    py_splitlines(text)
        .into_iter()
        .map(py_strip)
        .find(|line| !line.is_empty())
        .map(|line| clip(line, ERROR_LINE_MAX_CHARS))
        .unwrap_or_default()
}

/// Python's `str()` of a JSON value.
pub(crate) fn py_str_json(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => crate::prompts::value::py_str(&crate::prompts::port::from_json(other))
            .unwrap_or_else(|_| other.to_string()),
    }
}

/// `int(value)` for what a persisted ledger holds.
fn py_int(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0),
        Value::Bool(flag) => i64::from(*flag),
        Value::String(text) => py_strip(text).parse().unwrap_or(0),
        _ => 0,
    }
}

/// One passage of the operator's, whole, and where it can be read again
/// (`OperatorQuote`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct OperatorQuote {
    /// The passage, whole.
    pub text: String,
    /// Where it can be read again.
    pub source: String,
    /// A short label for it in the ledger.
    pub label: String,
}

impl OperatorQuote {
    /// A quote of `text` from `source` under `label`.
    pub fn new(
        text: impl Into<String>,
        source: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self {
            text: text.into(),
            source: source.into(),
            label: label.into(),
        }
    }

    /// The quote as the JSON object the ledger stores.
    pub fn to_dict(&self) -> Value {
        serde_json::json!({"text": self.text, "source": self.source, "label": self.label})
    }

    /// `OperatorQuote.from_value`: a mapping, or the bare text of an older
    /// ledger; `None` when there is no text.
    pub fn from_value(value: &Value) -> Option<Self> {
        if let Value::Object(map) = value {
            let field = |key: &str| {
                map.get(key)
                    .filter(|v| crate::contracts::types::is_truthy(v))
                    .map(py_str_json)
                    .unwrap_or_default()
            };
            let text = field("text");
            return (!text.is_empty()).then(|| Self::new(text, field("source"), field("label")));
        }
        crate::contracts::types::is_truthy(value).then(|| Self::new(py_str_json(value), "", ""))
    }
}

/// The passages of `message` that are the operator's (`operator_words`).
pub fn operator_words(message: &Message, is_operator: &dyn Fn(&Message) -> bool) -> Vec<String> {
    match message.metadata.get(OPERATOR_WORDS_METADATA_KEY) {
        Some(Value::Bool(false)) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str())
            .map(py_strip)
            .filter(|passage| !passage.is_empty())
            .map(str::to_string)
            .collect(),
        marked => {
            if marked == Some(&Value::Bool(true))
                || (message.role == MessageRole::User && is_operator(message))
            {
                let text = message.text();
                let text = py_strip(&text);
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![text.to_string()]
                }
            } else {
                Vec::new()
            }
        }
    }
}

/// The longest head of `text` within `room_tokens`, ended at a line, else a
/// word, boundary (`_cut_to_tokens`).
pub fn cut_to_tokens(text: &str, room_tokens: i64, rc: &LoopConstants) -> String {
    let all = chars(text);
    let (mut low, mut high) = (0usize, all.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if estimate_tokens(&string_of(&all[..middle]), rc) <= room_tokens {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let head = &all[..low];
    for boundary in ['\n', ' '] {
        if let Some(at) = rfind_char(head, boundary)
            && at >= low / 2
        {
            return string_of(&head[..at])
                .trim_end_matches(py_isspace)
                .to_string();
        }
    }
    string_of(head).trim_end_matches(py_isspace).to_string()
}

/// One identifier's entry: kind, rank, the line it stood on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentifierEntry {
    /// What kind of identifier it is (a path, a URL, ...).
    pub kind: String,
    /// The rank of its source.
    pub rank: i64,
    /// The line it stood on.
    pub context: String,
}

/// The structured state behind the ledger message (`Ledger`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Ledger {
    /// The operator's passages, whole.
    pub operator: Vec<OperatorQuote>,
    /// Quotes that fell out of the state at `_MAX_OPERATOR`, oldest first.
    pub operator_dropped: i64,
    /// Path -> last action; order is recency.
    pub files: IndexMap<String, String>,
    /// Value -> entry; order is recency.
    pub identifiers: IndexMap<String, IdentifierEntry>,
    /// Errors the compacted turns ran into.
    pub errors: Vec<String>,
    /// What was left to do.
    pub open_items: Vec<String>,
    /// How many messages the ledger stands for.
    pub compacted_messages: i64,
}

impl Ledger {
    /// Whether the ledger holds nothing.
    pub fn is_empty(&self) -> bool {
        self.operator.is_empty()
            && self.files.is_empty()
            && self.identifiers.is_empty()
            && self.errors.is_empty()
            && self.open_items.is_empty()
    }

    /// The ledger as the JSON object its message carries.
    pub fn to_dict(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "operator".into(),
            Value::Array(self.operator.iter().map(OperatorQuote::to_dict).collect()),
        );
        out.insert(
            "operator_dropped".into(),
            Value::from(self.operator_dropped),
        );
        out.insert(
            "files".into(),
            Value::Object(
                self.files
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
        );
        out.insert(
            "identifiers".into(),
            Value::Object(
                self.identifiers
                    .iter()
                    .map(|(k, e)| (k.clone(), serde_json::json!([e.kind, e.rank, e.context])))
                    .collect(),
            ),
        );
        out.insert("errors".into(), serde_json::json!(self.errors));
        out.insert("open_items".into(), serde_json::json!(self.open_items));
        out.insert(
            "compacted_messages".into(),
            Value::from(self.compacted_messages),
        );
        Value::Object(out)
    }

    /// `Ledger.from_dict`: anything but a mapping is an empty ledger.
    pub fn from_dict(data: &Value) -> Self {
        let Value::Object(data) = data else {
            return Self::default();
        };
        let list = |key: &str| -> Vec<Value> {
            match data.get(key) {
                Some(Value::Array(items)) => items.clone(),
                _ => Vec::new(),
            }
        };
        let mut identifiers = IndexMap::new();
        if let Some(Value::Object(map)) = data.get("identifiers") {
            for (key, value) in map {
                if let Value::Array(entry) = value
                    && entry.len() >= 2
                {
                    let context = entry.get(2).map(py_str_json).unwrap_or_default();
                    identifiers.insert(
                        key.clone(),
                        IdentifierEntry {
                            kind: py_str_json(&entry[0]),
                            rank: py_int(&entry[1]),
                            context,
                        },
                    );
                }
            }
        }
        let files = match data.get("files") {
            Some(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| (k.clone(), py_str_json(v)))
                .collect(),
            _ => IndexMap::new(),
        };
        let int_field = |key: &str| {
            data.get(key)
                .filter(|v| crate::contracts::types::is_truthy(v))
                .map_or(0, py_int)
        };
        Self {
            operator: list("operator")
                .iter()
                .filter_map(OperatorQuote::from_value)
                .collect(),
            operator_dropped: int_field("operator_dropped"),
            files,
            identifiers,
            errors: list("errors").iter().map(py_str_json).collect(),
            open_items: list("open_items").iter().map(py_str_json).collect(),
            compacted_messages: int_field("compacted_messages"),
        }
    }

    /// Fold another ledger's state in, `other` being the newer (`merge`).
    pub fn merge(&mut self, other: &Ledger) {
        self.operator_dropped += other.operator_dropped;
        for quote in &other.operator {
            self.add_operator(quote.clone());
        }
        for (path, action) in &other.files {
            self.touch(path, action);
        }
        for (value, entry) in &other.identifiers {
            self.identifier(&entry.kind, value, entry.rank, &entry.context);
        }
        for line in &other.errors {
            self.error(line);
        }
        if !other.open_items.is_empty() {
            self.open_items = other.open_items.clone();
        }
        self.compacted_messages += other.compacted_messages;
    }

    fn add_operator(&mut self, quote: OperatorQuote) {
        if quote.text.is_empty() || self.operator.iter().any(|held| held.text == quote.text) {
            return;
        }
        self.operator.push(quote);
        let excess = self.operator.len().saturating_sub(MAX_OPERATOR);
        self.operator.drain(..excess);
        self.operator_dropped += excess as i64;
    }

    /// Record `path` as last seen with `action` (`_touch`).
    pub fn touch(&mut self, path: &str, action: &str) {
        self.files.shift_remove(path);
        self.files.insert(path.to_string(), action.to_string());
        while self.files.len() > MAX_FILES {
            self.files.shift_remove_index(0);
        }
    }

    /// Record one identifier (`_identifier`).
    pub fn identifier(&mut self, kind: &str, value: &str, rank: i64, context: &str) {
        let mut rank = rank;
        let mut context = context.to_string();
        if let Some(previous) = self.identifiers.shift_remove(value) {
            if previous.rank < rank || (previous.rank == rank && context.is_empty()) {
                context = previous.context;
            }
            rank = rank.min(previous.rank);
        }
        self.identifiers.insert(
            value.to_string(),
            IdentifierEntry {
                kind: kind.to_string(),
                rank,
                context,
            },
        );
        if self.identifiers.len() > MAX_IDENTIFIERS {
            let worst = self.identifiers.values().map(|e| e.rank).max().unwrap_or(0);
            if let Some(index) = self.identifiers.values().position(|e| e.rank == worst) {
                self.identifiers.shift_remove_index(index);
            }
        }
    }

    /// Record one failure line (`_error`).
    pub fn error(&mut self, line: &str) {
        if !line.is_empty() && !self.errors.iter().any(|held| held == line) {
            self.errors.push(line.to_string());
            let excess = self.errors.len().saturating_sub(MAX_ERRORS);
            self.errors.drain(..excess);
        }
    }

    fn identifiers_from(&mut self, text: &str, rank: i64) {
        for line in py_splitlines(text) {
            for (kind, value) in extract_identifiers(line, false) {
                let line_context = context(line, &value);
                self.identifier(kind, &value, rank, &line_context);
            }
        }
    }

    /// Record what `messages` carry before they leave the window (`absorb`).
    pub fn absorb<'m>(
        &mut self,
        messages: impl IntoIterator<Item = &'m Message>,
        roles: &ToolRoleMap,
        is_operator: &dyn Fn(&Message) -> bool,
        skip: &dyn Fn(&Message) -> bool,
        tool_names: Option<&std::collections::HashMap<&str, &str>>,
        source: &str,
    ) {
        let mut names: std::collections::HashMap<String, String> = tool_names
            .map(|names| {
                names
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect()
            })
            .unwrap_or_default();
        for message in messages {
            if skip(message) {
                continue;
            }
            self.compacted_messages += 1;
            for passage in operator_words(message, is_operator) {
                self.add_operator(OperatorQuote::new(passage.clone(), source, ""));
                self.identifiers_from(&passage, RANK_OPERATOR);
            }
            for block in &message.content_blocks {
                match block {
                    ContentBlock::Text(text) if message.role == MessageRole::Assistant => {
                        self.identifiers_from(&text.text, RANK_STATED);
                    }
                    ContentBlock::ToolUse(call) => {
                        names.insert(call.tool_call_id.clone(), call.name.clone());
                        self.absorb_call(call, roles);
                    }
                    ContentBlock::ToolResult(result)
                        if !is_compacted_placeholder(&result.content) =>
                    {
                        let name = names.get(&result.tool_call_id).cloned().unwrap_or_default();
                        self.absorb_result(result, &name, source);
                    }
                    _ => {}
                }
            }
        }
    }

    fn absorb_call(&mut self, block: &ToolUseBlock, roles: &ToolRoleMap) {
        let arguments = arguments(block);
        let held = roles.roles_of(Some(&block.name));
        let path = path_argument(&arguments, roles);
        if !path.is_empty() {
            self.touch(&path, tool_action(&block.name, roles));
        }
        if held.contains(&ToolRole::RecordsPlan) {
            let options = DumpOptions {
                ensure_ascii: false,
                ..DumpOptions::default()
            };
            self.open_items = arguments
                .iter()
                .map(|(key, value)| {
                    let rendered = match value {
                        Value::String(text) => text.clone(),
                        other => dumps_serde(other, options),
                    };
                    let line = clip(&format!("{key}: {rendered}"), OPEN_ITEM_MAX_CHARS);
                    format!("plan ({}) — {line}", block.name)
                })
                .take(MAX_OPEN)
                .collect();
        } else if held.contains(&ToolRole::AsksUser) {
            let question = arguments.values().find_map(|v| match v {
                Value::String(text) if !py_strip(text).is_empty() => Some(text.clone()),
                _ => None,
            });
            if let Some(question) = question {
                self.open_items.push(clip(
                    &format!("asked the operator: {question}"),
                    OPEN_ITEM_MAX_CHARS,
                ));
                let excess = self.open_items.len().saturating_sub(MAX_OPEN);
                self.open_items.drain(..excess);
            }
        }
        for (kind, value) in extract_identifiers(&block.arguments_json, false) {
            if value != path && !self.files.contains_key(&value) {
                self.identifier(kind, &value, RANK_CALL, "");
            }
        }
    }

    /// Record one tool output: its failure, and the values on its distinct
    /// lines (`absorb_result`).
    pub fn absorb_result(&mut self, block: &ToolResultBlock, tool_name: &str, source: &str) {
        let content = match &block.canonical_content {
            Some(canonical) if !canonical.is_empty() => canonical.as_str(),
            _ => block.content.as_str(),
        };
        if block.metadata.get(OPERATOR_WORDS_METADATA_KEY) == Some(&Value::Bool(true))
            && !py_strip(content).is_empty()
        {
            let kept = match &block.canonical_ref {
                Some(reference) if !reference.is_empty() => format!("blob {reference}"),
                _ => source.to_string(),
            };
            let label = format!(
                "reply to {}",
                if tool_name.is_empty() {
                    "a question"
                } else {
                    tool_name
                }
            );
            self.add_operator(OperatorQuote::new(py_strip(content), kept, label));
            self.identifiers_from(content, RANK_OPERATOR);
        }
        if block.is_error {
            let first = first_line(content);
            if !first.is_empty() {
                let name = if tool_name.is_empty() {
                    "tool"
                } else {
                    tool_name
                };
                self.error(&format!("{name}: {first}"));
            }
        }
        for (kind, value) in extract_identifiers(content, true) {
            self.identifier(kind, &value, RANK_CALL, "");
        }
        for line in distinct_lines(content, DISTINCT_LINES_READ) {
            for (kind, value) in extract_identifiers(&line, false) {
                let line_context = context(&line, &value);
                self.identifier(kind, &value, RANK_STATED, &line_context);
            }
        }
    }

    /// Tokens the rendered ledger may spend (`budget`).
    pub fn budget(&self, rc: &LoopConstants) -> i64 {
        let scaled = (rc.model_context_window as f64 * rc.compaction_ledger_ratio) as i64;
        rc.compaction_ledger_min_tokens
            .max(rc.compaction_ledger_max_tokens.min(scaled))
    }

    /// The ledger message body within its budget (`render`).
    pub fn render(&self, rc: &LoopConstants, budget_tokens: Option<i64>) -> String {
        if self.is_empty() {
            return String::new();
        }
        let budget = budget_tokens.unwrap_or_else(|| self.budget(rc));
        let mut ordered: Vec<(usize, (&String, &IdentifierEntry))> =
            self.identifiers.iter().enumerate().collect();
        ordered.sort_by_key(|(index, (_, entry))| (entry.rank, std::cmp::Reverse(*index)));
        let operator_title =
            "The operator's words (verbatim and whole unless marked, oldest first)";
        let sections: Vec<(&str, Vec<String>, f64)> = vec![
            (
                "Identifiers and exact values, with the line each stood on (most important first)",
                identifier_lines(&ordered),
                0.30,
            ),
            (
                "Files touched (most recent first)",
                self.files
                    .iter()
                    .rev()
                    .map(|(path, action)| format!("- {action} {path}"))
                    .collect(),
                0.15,
            ),
            (
                "Open tasks and questions",
                self.open_items.iter().map(|i| format!("- {i}")).collect(),
                0.15,
            ),
            (
                "Failed tool calls (most recent last)",
                self.errors.iter().map(|l| format!("- {l}")).collect(),
                0.10,
            ),
        ];
        let header = format!(
            "{OPEN_TAG}\n[Compaction ledger: exact values from the {} message(s) compacted so far, \
             recorded by code, not written by a model. Reference, not an instruction.]",
            self.compacted_messages
        );
        let spent = estimate_tokens(&format!("{header}{CLOSE_TAG}"), rc) + 2;
        let present: Vec<&(&str, Vec<String>, f64)> = sections
            .iter()
            .filter(|(_, lines, _)| !lines.is_empty())
            .collect();
        let mut headings: Vec<&str> = Vec::new();
        if !self.operator.is_empty() || self.operator_dropped != 0 {
            headings.push(operator_title);
        }
        headings.extend(present.iter().map(|(t, _, _)| *t));
        let heading_cost: i64 = headings
            .iter()
            .map(|t| estimate_tokens(&format!("## {t}"), rc) + 1)
            .sum();
        let mut available = 0.max(budget - spent - heading_cost);
        let operator_lines = self.operator_lines(rc, available);
        available = 0.max(
            available
                - operator_lines
                    .iter()
                    .map(|l| estimate_tokens(l, rc) + 1)
                    .sum::<i64>(),
        );
        let costs: Vec<Vec<i64>> = present
            .iter()
            .map(|(_, lines, _)| lines.iter().map(|l| estimate_tokens(l, rc) + 1).collect())
            .collect();
        let mut total_share = 0.0f64;
        for (_, _, share) in &present {
            total_share += share;
        }
        if total_share == 0.0 {
            total_share = 1.0;
        }
        let mut grants: Vec<i64> = present
            .iter()
            .map(|(_, _, share)| (available as f64 * share / total_share) as i64)
            .collect();
        let need: Vec<i64> = costs.iter().map(|c| c.iter().sum()).collect();
        let mut spare: i64 = grants.iter().zip(&need).map(|(g, n)| 0.max(g - n)).sum();
        for index in 0..present.len() {
            if need[index] > grants[index] && spare > 0 {
                let extra = spare.min(need[index] - grants[index]);
                grants[index] += extra;
                spare -= extra;
            }
        }
        let mut out = vec![header];
        if !operator_lines.is_empty() {
            out.push(format!("## {operator_title}"));
            out.extend(operator_lines);
        }
        for (index, (title, lines, _)) in present.iter().enumerate() {
            let cost = &costs[index];
            let keep_newest = title.starts_with("Failed");
            let order: Vec<usize> = if keep_newest {
                (0..lines.len()).rev().collect()
            } else {
                (0..lines.len()).collect()
            };
            let mut chosen = Vec::new();
            let mut used = 0;
            for position in order {
                if used + cost[position] > grants[index] {
                    break;
                }
                chosen.push(position);
                used += cost[position];
            }
            if chosen.is_empty() {
                continue;
            }
            chosen.sort_unstable();
            let omitted = lines.len() - chosen.len();
            out.push(if omitted > 0 {
                format!("## {title} ({omitted} omitted)")
            } else {
                format!("## {title}")
            });
            out.extend(chosen.into_iter().map(|p| lines[p].clone()));
        }
        out.push(CLOSE_TAG.to_string());
        out.join("\n")
    }

    fn operator_lines(&self, rc: &LoopConstants, room: i64) -> Vec<String> {
        let mut lines = Vec::new();
        let mut used = 0;
        let mut full = false;
        let mut omitted: Vec<&OperatorQuote> = Vec::new();
        for quote in self.operator.iter().rev() {
            if full {
                omitted.push(quote);
                continue;
            }
            let whole = quote_line(quote, &quote.text);
            let cost = estimate_tokens(&whole, rc) + 1;
            if used + cost <= room {
                lines.push(whole);
                used += cost;
                continue;
            }
            full = true;
            let text_chars = quote.text.chars().count();
            let marker_cost = estimate_tokens(
                &format!(
                    "{}\n{}",
                    quote_line(quote, ""),
                    cut_marker(quote, text_chars)
                ),
                rc,
            ) + 1;
            let head = if room - used - marker_cost >= OPERATOR_CUT_MIN_TOKENS {
                cut_to_tokens(&quote.text, room - used - marker_cost, rc)
            } else {
                String::new()
            };
            if head.is_empty() {
                omitted.push(quote);
            } else {
                let missing = text_chars - head.chars().count();
                lines.push(quote_line(
                    quote,
                    &format!("{head}\n{}", cut_marker(quote, missing)),
                ));
            }
        }
        lines.reverse();
        let count = omitted.len() as i64 + self.operator_dropped;
        if count != 0 {
            let mut sources: BTreeSet<String> = omitted
                .iter()
                .map(|q| {
                    if q.source.is_empty() {
                        TRANSCRIPT_SOURCE.to_string()
                    } else {
                        q.source.clone()
                    }
                })
                .collect();
            if self.operator_dropped != 0 {
                sources.insert(TRANSCRIPT_SOURCE.to_string());
            }
            let sources: Vec<String> = sources.into_iter().collect();
            lines.insert(
                0,
                format!(
                    "- [{count} earlier message(s) of the operator's words omitted for room — \
                     full text in {}]",
                    sources.join(", ")
                ),
            );
        }
        lines
    }
}

/// One quote's line in the rendered ledger (`_quote_line`).
pub fn quote_line(quote: &OperatorQuote, text: &str) -> String {
    if quote.label.is_empty() {
        format!("- {text}")
    } else {
        format!("- ({}) {text}", quote.label)
    }
}

/// What stands for the cut tail of a quote (`_cut_marker`).
pub fn cut_marker(quote: &OperatorQuote, missing: impl std::fmt::Display) -> String {
    let source = if quote.source.is_empty() {
        TRANSCRIPT_SOURCE
    } else {
        &quote.source
    };
    format!("[… {missing} more characters of the operator's words — full text in {source}]")
}

/// One entry per source line, in priority order (`_identifier_lines`).
pub fn identifier_lines(ordered: &[(usize, (&String, &IdentifierEntry))]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (_, (value, entry)) in ordered {
        let text = if !entry.context.is_empty() && entry.context.contains(value.as_str()) {
            entry.context.clone()
        } else {
            (*value).clone()
        };
        if !seen.insert(text.clone()) {
            continue;
        }
        lines.push(format!("- {text}"));
    }
    lines
}

/// `is_ledger(message)`: the message carries ledger state.
pub fn is_ledger(message: &Message) -> bool {
    message
        .metadata
        .get(LEDGER_METADATA_KEY)
        .is_some_and(|v| !v.is_null())
}

/// Every ledger message of the history merged, oldest first
/// (`ledger_from_history`).
pub fn ledger_from_history<'a>(history: impl IntoIterator<Item = &'a Message>) -> Ledger {
    let mut merged = Ledger::default();
    for message in history {
        if is_ledger(message) {
            let state = message
                .metadata
                .get(LEDGER_METADATA_KEY)
                .cloned()
                .unwrap_or(Value::Null);
            merged.merge(&Ledger::from_dict(&state));
        }
    }
    merged
}

/// The ledger as a user-role message carrying its own state, or `None` when
/// empty (`ledger_message`).
pub fn ledger_message(
    ledger: &Ledger,
    rc: &LoopConstants,
    seeded_key: Option<&str>,
) -> Option<Message> {
    let body = ledger.render(rc, None);
    if body.is_empty() {
        return None;
    }
    let mut message = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(body))],
    );
    message
        .metadata
        .insert(LEDGER_METADATA_KEY.to_string(), ledger.to_dict());
    if let Some(key) = seeded_key.filter(|k| !k.is_empty()) {
        message.metadata.insert(key.to_string(), Value::Bool(true));
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_compile_and_find() {
        let found = extract_identifiers("see https://x.io/a and 10.0.0.1:8080 v1.2.3", true);
        assert_eq!(
            found,
            [
                ("url", "https://x.io/a".to_string()),
                ("host:port", "10.0.0.1:8080".to_string()),
                ("version", "v1.2.3".to_string())
            ]
        );
    }

    #[test]
    fn clip_at_boundaries() {
        assert_eq!(clip("  short ", 10), "short");
        assert_eq!(clip("aaaa bbbb cccc", 11), "aaaa bbbb …");
    }
}
