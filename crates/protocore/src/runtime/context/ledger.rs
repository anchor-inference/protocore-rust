// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/ledger.py @ ea08fcd.
//!
//! The compaction ledger: facts that leave the window are carried by code.
//! Whenever compaction takes something out of the window, the same pass
//! records the operator's words verbatim, the files touched by role, values
//! of recognisable shape, failed calls, and the latest plan and questions.
//! The ledger is one user-role message tagged [`LEDGER_METADATA_KEY`] that
//! holds its structured state in that metadata and is rebuilt on every pass.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use crate::runtime::text_analysis::pyre::Regex;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use crate::contracts::types::{
    COMPACTION_LEDGER_METADATA_KEY, ContentBlock, Message, MessageRole,
    OPERATOR_WORDS_METADATA_KEY, SESSION_HISTORY_SEED_METADATA_KEY, SESSION_SEED_MASK_METADATA_KEY,
    TextBlock, ToolResultBlock, ToolUseBlock,
};
use crate::json_utils::{DumpOptions, dumps_serde, loads_lenient};
use crate::prompts::env::py_isspace;
use crate::runtime::context::carrier::py_split_join;
use crate::runtime::result_eviction::py_splitlines;
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::tool_arguments::string_argument;
use crate::runtime::wire_format::{SeedMask, is_compacted_placeholder, parse_seed_mask, py_strip};

/// On the ledger message: its structured state (`LEDGER_METADATA_KEY`).
pub const LEDGER_METADATA_KEY: &str = COMPACTION_LEDGER_METADATA_KEY;

/// The ledger message's opening tag (`_OPEN_TAG`).
pub const OPEN_TAG: &str = "<compaction-ledger>";
/// The ledger message's closing tag (`_CLOSE_TAG`).
pub const CLOSE_TAG: &str = "</compaction-ledger>";

/// How many operator quotes the state keeps (`_MAX_OPERATOR`).
pub const MAX_OPERATOR: usize = 40;
/// Of those, the most that may be quotes carried in from earlier runs
/// (`_MAX_SEEDED_OPERATOR`).
pub const MAX_SEEDED_OPERATOR: usize = 12;
/// The most characters those quotes may hold in all
/// (`_MAX_SEEDED_OPERATOR_CHARS`).
pub const MAX_SEEDED_OPERATOR_CHARS: usize = 32_000;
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
/// How an open item that records a plan begins (`_PLAN_PREFIX`).
pub const PLAN_PREFIX: &str = "plan (";
/// How an item recorded from an earlier run is marked where it is shown
/// (`_EARLIER_ITEM_LABEL`).
pub const EARLIER_ITEM_LABEL: &str = "(earlier run) ";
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
/// Rank of whatever is read from a message an earlier run produced.
pub const RANK_EARLIER: i64 = 3;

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
                    crate::runtime::text_analysis::pyre::compile(source, false)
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

fn signature_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        crate::runtime::text_analysis::pyre::compile(SIGNATURE_PATTERN, false).expect("compiles")
    })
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
            .unwrap_or_else(|_| crate::json_utils::marker::text(other)),
    }
}

/// What Python raises where the pin reads a persisted ledger and a value is
/// not one `int()` / `float()` takes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LedgerValueError {
    /// A `ValueError`: the text of a string that is no number.
    Value(String),
    /// A `TypeError`: a value of a type neither takes.
    Type(String),
}

impl LedgerValueError {
    /// The exception's message.
    pub fn message(&self) -> &str {
        match self {
            Self::Value(text) | Self::Type(text) => text,
        }
    }
}

fn py_type_of(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `int(value)` for what a persisted ledger holds: what Python's `int`
/// takes, and the error it raises for the rest.
fn py_int(value: &Value) -> Result<i64, LedgerValueError> {
    match value {
        Value::Number(number) => Ok(number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0)),
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::String(text) => match crate::contracts::types::lax::python_int(text) {
            Some(number) => Ok(number),
            None => {
                let body = text.trim();
                let digits = body.strip_prefix(['+', '-']).unwrap_or(body);
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
                    // A whole number past 64 bits: held at the end it reaches.
                    Ok(if body.starts_with('-') {
                        i64::MIN
                    } else {
                        i64::MAX
                    })
                } else {
                    Err(LedgerValueError::Value(format!(
                        "invalid literal for int() with base 10: {}",
                        crate::prompts::str_repr(text)
                    )))
                }
            }
        },
        other => Err(LedgerValueError::Type(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            py_type_of(other)
        ))),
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
    /// Whether it stood in a message a session seed carried in from an
    /// earlier run.
    pub seeded: bool,
}

impl OperatorQuote {
    /// A quote of `text` from `source` under `label`, this run's own.
    pub fn new(
        text: impl Into<String>,
        source: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self::seeded(text, source, label, false)
    }

    /// A quote of `text` from `source` under `label`, from an earlier run
    /// when `seeded`.
    pub fn seeded(
        text: impl Into<String>,
        source: impl Into<String>,
        label: impl Into<String>,
        seeded: bool,
    ) -> Self {
        Self {
            text: text.into(),
            source: source.into(),
            label: label.into(),
            seeded,
        }
    }

    /// The quote as the JSON object the ledger stores.
    pub fn to_dict(&self) -> Value {
        serde_json::json!({
            "text": self.text,
            "source": self.source,
            "label": self.label,
            "seeded": self.seeded,
        })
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
            return (!text.is_empty()).then(|| {
                Self::seeded(
                    text,
                    field("source"),
                    field("label"),
                    map.get("seeded") == Some(&Value::Bool(true)),
                )
            });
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
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct Ledger {
    /// The operator's passages, whole; an earlier run's before this run's.
    pub operator: Vec<OperatorQuote>,
    /// This run's quotes that fell out of the state at `_MAX_OPERATOR`.
    pub operator_dropped: i64,
    /// The same for quotes carried in from earlier runs.
    pub seeded_dropped: i64,
    /// Path -> last action; order is recency.
    pub files: IndexMap<String, String>,
    /// Value -> entry; order is recency.
    pub identifiers: IndexMap<String, IdentifierEntry>,
    /// How many of the first entries of `files` an earlier run recorded.
    pub files_seeded: usize,
    /// Errors the compacted turns ran into.
    pub errors: Vec<String>,
    /// How many leading entries of `errors` are an earlier run's.
    pub errors_seeded: usize,
    /// This run's plan and the questions it asked, oldest first.
    pub open_items: Vec<String>,
    /// When the plan in `open_items` was recorded (the message's time).
    pub plan_at: f64,
    /// An earlier run's plan and questions, oldest first.
    pub earlier_open: Vec<String>,
    /// When the plan in `earlier_open` was recorded.
    pub earlier_plan_at: f64,
    /// How many messages the ledger stands for.
    pub compacted_messages: i64,
    /// Whether anything in the state was read from a message this run
    /// produced.
    pub own_content: bool,
}

/// `float(value)` for what a persisted ledger holds.
fn py_float(value: &Value) -> Result<f64, LedgerValueError> {
    match value {
        Value::Number(number) => Ok(number.as_f64().unwrap_or(0.0)),
        Value::Bool(flag) => Ok(f64::from(u8::from(*flag))),
        Value::String(text) => crate::contracts::types::lax::python_float(text).ok_or_else(|| {
            LedgerValueError::Value(format!(
                "could not convert string to float: {}",
                crate::prompts::str_repr(text)
            ))
        }),
        other => Err(LedgerValueError::Type(format!(
            "float() argument must be a string or a real number, not '{}'",
            py_type_of(other)
        ))),
    }
}

/// When a message was made, as `message.created_at.timestamp()` reads it: a
/// naive value is read as local time.
fn message_time(message: &Message) -> f64 {
    if let Some(seconds) = message.created_at.unix_seconds_f64() {
        return seconds;
    }
    match message
        .created_at
        .naive_local()
        .to_zoned(jiff::tz::TimeZone::system())
    {
        Ok(zoned) => {
            let stamp = zoned.timestamp();
            stamp.as_second() as f64 + f64::from(stamp.subsec_nanosecond() / 1_000) / 1e6
        }
        Err(_) => 0.0,
    }
}

fn holds_plan(items: &[String]) -> bool {
    items.iter().any(|item| item.starts_with(PLAN_PREFIX))
}

/// Open items after `incoming`, the newer, joins `held` (`_merge_items`).
pub fn merge_items(
    held: &[String],
    held_at: f64,
    incoming: &[String],
    incoming_at: f64,
) -> (Vec<String>, f64) {
    if incoming.is_empty() {
        return (held.to_vec(), held_at);
    }
    if holds_plan(incoming) {
        if holds_plan(held) && incoming_at < held_at {
            return (held.to_vec(), held_at);
        }
        return (incoming.to_vec(), incoming_at);
    }
    let mut merged = held.to_vec();
    merged.extend(incoming.iter().filter(|item| !held.contains(item)).cloned());
    let excess = merged.len().saturating_sub(MAX_OPEN);
    merged.drain(..excess);
    (merged, held_at)
}

impl Ledger {
    /// Whether the ledger holds nothing.
    pub fn is_empty(&self) -> bool {
        self.operator.is_empty()
            && self.files.is_empty()
            && self.identifiers.is_empty()
            && self.errors.is_empty()
            && self.open_items.is_empty()
            && self.earlier_open.is_empty()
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
        out.insert("seeded_dropped".into(), Value::from(self.seeded_dropped));
        out.insert("own_content".into(), Value::Bool(self.own_content));
        out.insert(
            "files".into(),
            Value::Object(
                self.files
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
        );
        out.insert("files_seeded".into(), Value::from(self.files_seeded));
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
        out.insert("errors_seeded".into(), Value::from(self.errors_seeded));
        out.insert("open_items".into(), serde_json::json!(self.open_items));
        out.insert("plan_at".into(), float_value(self.plan_at));
        out.insert("earlier_open".into(), serde_json::json!(self.earlier_open));
        out.insert("earlier_plan_at".into(), float_value(self.earlier_plan_at));
        out.insert(
            "compacted_messages".into(),
            Value::from(self.compacted_messages),
        );
        Value::Object(out)
    }

    /// `Ledger.from_dict`: anything but a mapping is an empty ledger; a value
    /// `int()` or `float()` refuses is the error the pin raises.
    pub fn from_dict(data: &Value) -> Result<Self, LedgerValueError> {
        let Value::Object(data) = data else {
            return Ok(Self::default());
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
                            rank: py_int(&entry[1])?,
                            context,
                        },
                    );
                }
            }
        }
        let files: IndexMap<String, String> = match data.get("files") {
            Some(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| (k.clone(), py_str_json(v)))
                .collect(),
            _ => IndexMap::new(),
        };
        let errors: Vec<String> = list("errors").iter().map(py_str_json).collect();
        let int_field = |key: &str| -> Result<i64, LedgerValueError> {
            match data.get(key) {
                Some(v) if crate::contracts::types::is_truthy(v) => py_int(v),
                _ => Ok(0),
            }
        };
        let float_field = |key: &str| -> Result<f64, LedgerValueError> {
            match data.get(key) {
                Some(v) if crate::contracts::types::is_truthy(v) => py_float(v),
                _ => Ok(0.0),
            }
        };
        let seeded_count = |key: &str, held: usize| -> Result<usize, LedgerValueError> {
            Ok(held.min(int_field(key)?.max(0) as usize))
        };
        Ok(Self {
            operator: list("operator")
                .iter()
                .filter_map(OperatorQuote::from_value)
                .collect(),
            operator_dropped: int_field("operator_dropped")?,
            seeded_dropped: int_field("seeded_dropped")?,
            // A ledger written before the flag existed was persisted, so it
            // was this run's.
            own_content: data.get("own_content") != Some(&Value::Bool(false)),
            files_seeded: seeded_count("files_seeded", files.len())?,
            files,
            identifiers,
            errors_seeded: seeded_count("errors_seeded", errors.len())?,
            errors,
            open_items: list("open_items").iter().map(py_str_json).collect(),
            plan_at: float_field("plan_at")?,
            earlier_open: list("earlier_open").iter().map(py_str_json).collect(),
            earlier_plan_at: float_field("earlier_plan_at")?,
            compacted_messages: int_field("compacted_messages")?,
        })
    }

    /// Re-read this state as what an earlier run recorded
    /// (`as_earlier_run`).
    pub fn as_earlier_run(&mut self) {
        for quote in &mut self.operator {
            quote.seeded = true;
        }
        self.seeded_dropped = self.seeded_dropped.saturating_add(self.operator_dropped);
        self.operator_dropped = 0;
        for entry in self.identifiers.values_mut() {
            entry.rank = entry.rank.max(RANK_EARLIER);
        }
        self.files_seeded = self.files.len();
        self.errors_seeded = self.errors.len();
        if holds_plan(&self.open_items) {
            self.earlier_plan_at = self.plan_at;
        }
        let mut earlier = std::mem::take(&mut self.earlier_open);
        earlier.append(&mut self.open_items);
        let excess = earlier.len().saturating_sub(MAX_OPEN);
        earlier.drain(..excess);
        self.earlier_open = earlier;
        self.plan_at = 0.0;
        self.own_content = false;
    }

    /// Fold another ledger's state in, `other` being the newer (`merge`).
    pub fn merge(&mut self, other: &Ledger) {
        // Each persisted ledger was built by merging the one before it, so
        // the counters of a later one already include an earlier one's.
        self.operator_dropped = self.operator_dropped.max(other.operator_dropped);
        self.seeded_dropped = self.seeded_dropped.max(other.seeded_dropped);
        self.own_content = self.own_content || other.own_content;
        for quote in &other.operator {
            self.add_operator(quote.clone());
        }
        for (index, (path, action)) in other.files.iter().enumerate() {
            self.touch(path, action, index < other.files_seeded);
        }
        for (value, entry) in &other.identifiers {
            self.identifier(&entry.kind, value, entry.rank, &entry.context);
        }
        for (index, line) in other.errors.iter().enumerate() {
            self.error(line, index < other.errors_seeded);
        }
        (self.open_items, self.plan_at) = merge_items(
            &self.open_items,
            self.plan_at,
            &other.open_items,
            other.plan_at,
        );
        (self.earlier_open, self.earlier_plan_at) = merge_items(
            &self.earlier_open,
            self.earlier_plan_at,
            &other.earlier_open,
            other.earlier_plan_at,
        );
        if holds_plan(&self.open_items) {
            // This run's plan stands; an earlier run's is not shown beside it.
            self.earlier_open = Vec::new();
            self.earlier_plan_at = 0.0;
        }
        self.compacted_messages = self.compacted_messages.max(other.compacted_messages);
    }

    /// Record a quote; the state keeps earlier runs' quotes before this
    /// run's (`_add_operator`).
    fn add_operator(&mut self, quote: OperatorQuote) {
        if quote.text.is_empty() {
            return;
        }
        if let Some(at) = self
            .operator
            .iter()
            .position(|held| held.text == quote.text)
        {
            if quote.seeded && !self.operator[at].seeded {
                // Said in this run as well: it counts where this run said it.
                return;
            }
            // A passage said again counts where it was said last.
            self.operator.remove(at);
        }
        if quote.seeded {
            let earlier = self.operator.iter().filter(|q| q.seeded).count();
            self.operator.insert(earlier, quote);
        } else {
            self.operator.push(quote);
        }
        loop {
            let earlier: Vec<&OperatorQuote> = self.operator.iter().filter(|q| q.seeded).collect();
            if earlier.len() <= MAX_SEEDED_OPERATOR
                && (earlier.len() <= 1
                    || earlier
                        .iter()
                        .map(|q| q.text.chars().count())
                        .sum::<usize>()
                        <= MAX_SEEDED_OPERATOR_CHARS)
            {
                break;
            }
            self.operator.remove(0);
            self.seeded_dropped = self.seeded_dropped.saturating_add(1);
        }
        while self.operator.len() > MAX_OPERATOR {
            let gone = self.operator.remove(0);
            if gone.seeded {
                self.seeded_dropped = self.seeded_dropped.saturating_add(1);
            } else {
                self.operator_dropped = self.operator_dropped.saturating_add(1);
            }
        }
    }

    /// Record `path` as last seen with `action` (`_touch`).
    pub fn touch(&mut self, path: &str, action: &str, seeded: bool) {
        if seeded {
            // An earlier run's touch is older than anything this run
            // recorded, and newer than the earlier touches already held.
            if !self.files.contains_key(path) {
                let at = self.files_seeded.min(self.files.len());
                self.files
                    .shift_insert(at, path.to_string(), action.to_string());
                self.files_seeded += 1;
                self.trim_files();
            }
            return;
        }
        if let Some(index) = self.files.get_index_of(path) {
            if index < self.files_seeded {
                self.files_seeded -= 1;
            }
            self.files.shift_remove(path);
        }
        self.files.insert(path.to_string(), action.to_string());
        self.trim_files();
    }

    fn trim_files(&mut self) {
        while self.files.len() > MAX_FILES {
            self.files.shift_remove_index(0);
            self.files_seeded = self.files_seeded.saturating_sub(1);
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
    pub fn error(&mut self, line: &str, seeded: bool) {
        if line.is_empty() {
            return;
        }
        if let Some(at) = self.errors.iter().position(|held| held == line) {
            if seeded || at >= self.errors_seeded {
                return;
            }
            // This run saw it too: it counts where this run saw it.
            self.errors.remove(at);
            self.errors_seeded -= 1;
            self.errors.push(line.to_string());
            return;
        }
        if seeded {
            self.errors.insert(self.errors_seeded, line.to_string());
            self.errors_seeded += 1;
        } else {
            self.errors.push(line.to_string());
        }
        let excess = self.errors.len().saturating_sub(MAX_ERRORS);
        self.errors.drain(..excess);
        self.errors_seeded = self.errors_seeded.saturating_sub(excess);
    }

    fn identifiers_from(&mut self, text: &str, rank: i64, seeded: bool) {
        let rank = if seeded { rank.max(RANK_EARLIER) } else { rank };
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
            let seeded = is_seeded_message(message);
            self.own_content = self.own_content || !seeded;
            for passage in operator_words(message, is_operator) {
                self.add_operator(OperatorQuote::seeded(passage.clone(), source, "", seeded));
                self.identifiers_from(&passage, RANK_OPERATOR, seeded);
            }
            for block in &message.content_blocks {
                match block {
                    ContentBlock::Text(text) if message.role == MessageRole::Assistant => {
                        self.identifiers_from(&text.text, RANK_STATED, seeded);
                    }
                    ContentBlock::ToolUse(call) => {
                        names.insert(call.tool_call_id.clone(), call.name.clone());
                        self.absorb_call(call, roles, seeded, message_time(message));
                    }
                    ContentBlock::ToolResult(result)
                        if !is_compacted_placeholder(&result.content) =>
                    {
                        let name = names.get(&result.tool_call_id).cloned().unwrap_or_default();
                        self.absorb_result(result, &name, source, seeded);
                    }
                    _ => {}
                }
            }
        }
    }

    fn absorb_call(&mut self, block: &ToolUseBlock, roles: &ToolRoleMap, seeded: bool, at: f64) {
        let arguments = arguments(block);
        let held = roles.roles_of(Some(&block.name));
        let path = path_argument(&arguments, roles);
        if !path.is_empty() {
            self.touch(&path, tool_action(&block.name, roles), seeded);
        }
        if held.contains(&ToolRole::RecordsPlan) {
            let options = DumpOptions {
                ensure_ascii: false,
                ..DumpOptions::default()
            };
            let items: Vec<String> = arguments
                .iter()
                .map(|(key, value)| {
                    let rendered = match value {
                        Value::String(text) => text.clone(),
                        other => dumps_serde(other, options),
                    };
                    let line = clip(&format!("{key}: {rendered}"), OPEN_ITEM_MAX_CHARS);
                    format!("{PLAN_PREFIX}{}) — {line}", block.name)
                })
                .take(MAX_OPEN)
                .collect();
            self.record_plan(items, seeded, at);
        } else if held.contains(&ToolRole::AsksUser) {
            let question = arguments.values().find_map(|v| match v {
                Value::String(text) if !py_strip(text).is_empty() => Some(text.clone()),
                _ => None,
            });
            if let Some(question) = question {
                self.record_question(
                    clip(
                        &format!("asked the operator: {question}"),
                        OPEN_ITEM_MAX_CHARS,
                    ),
                    seeded,
                );
            }
        }
        for (kind, value) in extract_identifiers(&block.arguments_json, false) {
            if value != path && !self.files.contains_key(&value) {
                self.identifier(
                    kind,
                    &value,
                    if seeded { RANK_EARLIER } else { RANK_CALL },
                    "",
                );
            }
        }
    }

    /// Record a plan: the latest one stands, whichever order the passes met
    /// them in (`_record_plan`).
    fn record_plan(&mut self, items: Vec<String>, seeded: bool, at: f64) {
        if seeded {
            if holds_plan(&self.open_items)
                || (holds_plan(&self.earlier_open) && at < self.earlier_plan_at)
            {
                return;
            }
            self.earlier_open = items;
            self.earlier_plan_at = at;
            return;
        }
        if holds_plan(&self.open_items) && at < self.plan_at {
            return;
        }
        self.open_items = items;
        self.plan_at = at;
        self.earlier_open = Vec::new();
        self.earlier_plan_at = 0.0;
    }

    fn record_question(&mut self, item: String, seeded: bool) {
        if seeded {
            if holds_plan(&self.open_items) {
                // Asked before this run's plan was made; that plan replaced it.
                return;
            }
            self.earlier_open.push(item);
            let excess = self.earlier_open.len().saturating_sub(MAX_OPEN);
            self.earlier_open.drain(..excess);
            return;
        }
        self.open_items.push(item);
        let excess = self.open_items.len().saturating_sub(MAX_OPEN);
        self.open_items.drain(..excess);
    }

    /// Record one tool output: its failure, and the values on its distinct
    /// lines (`absorb_result`).
    pub fn absorb_result(
        &mut self,
        block: &ToolResultBlock,
        tool_name: &str,
        source: &str,
        seeded: bool,
    ) {
        self.own_content = self.own_content || !seeded;
        let mut content: String = match &block.canonical_content {
            Some(canonical) if !canonical.is_empty() => canonical.clone(),
            _ => block.content.clone(),
        };
        let operator_reply =
            block.metadata.get(OPERATOR_WORDS_METADATA_KEY) == Some(&Value::Bool(true));
        // A session seed's own mask says how big an output was, not what it
        // held: its wording is no value anybody used, and its sizes and
        // counts would be read as identifiers. What it kept of the output is
        // read. The mask is the seed's, so it is looked for only in a seeded
        // output the seed marked as masked (or, for a seed written before the
        // mark, one that has the mask's shape).
        let mask_flag = block.metadata.get(SESSION_SEED_MASK_METADATA_KEY);
        let mut mask: Option<SeedMask> = None;
        if seeded
            && mask_flag != Some(&Value::Bool(false))
            && (mask_flag == Some(&Value::Bool(true)) || !operator_reply)
        {
            mask = parse_seed_mask(&content);
        }
        let mut quoted = content.clone();
        if let Some(held) = &mask {
            content = held.lines.join("\n");
            // What the seed kept of a long reply is quoted, and the quote says
            // it is the head of something longer.
            let mut quoted_lines = held.lines.clone();
            quoted_lines.push(masked_reply_cut_note(&held.characters));
            quoted = quoted_lines.join("\n");
        }
        let content = content.as_str();
        if operator_reply && !py_strip(&quoted).is_empty() {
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
            self.add_operator(OperatorQuote::seeded(
                py_strip(&quoted),
                kept,
                label,
                seeded,
            ));
            self.identifiers_from(content, RANK_OPERATOR, seeded);
        }
        if block.is_error || mask.as_ref().is_some_and(|held| held.reported_error) {
            let first = first_line(content);
            if !first.is_empty() {
                let name = if tool_name.is_empty() {
                    "tool"
                } else {
                    tool_name
                };
                self.error(&format!("{name}: {first}"), seeded);
            }
        }
        for (kind, value) in extract_identifiers(content, true) {
            self.identifier(
                kind,
                &value,
                if seeded { RANK_EARLIER } else { RANK_CALL },
                "",
            );
        }
        for line in distinct_lines(content, DISTINCT_LINES_READ) {
            for (kind, value) in extract_identifiers(&line, false) {
                let line_context = context(&line, &value);
                self.identifier(
                    kind,
                    &value,
                    if seeded { RANK_EARLIER } else { RANK_STATED },
                    &line_context,
                );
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
        let own_quotes: Vec<&OperatorQuote> = self.operator.iter().filter(|q| !q.seeded).collect();
        let earlier_quotes: Vec<&OperatorQuote> =
            self.operator.iter().filter(|q| q.seeded).collect();
        let operator_title =
            "The operator's words (verbatim and whole unless marked, oldest first)";
        let earlier_title = "The operator's words in earlier runs of this session (verbatim; context only, what the operator says in this run takes precedence)";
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
                self.open_items
                    .iter()
                    .map(|i| format!("- {i}"))
                    .chain(
                        self.earlier_open
                            .iter()
                            .map(|i| format!("- {EARLIER_ITEM_LABEL}{i}")),
                    )
                    .collect(),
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
        if !own_quotes.is_empty() || self.operator_dropped != 0 {
            headings.push(operator_title);
        }
        headings.extend(present.iter().map(|(t, _, _)| *t));
        let heading_cost: i64 = headings
            .iter()
            .map(|t| estimate_tokens(&format!("## {t}"), rc) + 1)
            .sum();
        let room = 0.max(budget - spent - heading_cost);
        // What an earlier run's quotes are owed whatever else is in the
        // ledger: their heading and the line that says how many are not
        // shown and where they are.
        let mut earlier_cap = (budget as f64 * rc.compaction_ledger_seeded_quote_share) as i64;
        let guaranteed = if earlier_cap > 0 {
            rc.compaction_ledger_seeded_quote_min_tokens
        } else {
            0
        };
        let earlier_heading = estimate_tokens(&format!("## {earlier_title}"), rc) + 1;
        let mut earlier_floor = if !earlier_quotes.is_empty() || self.seeded_dropped != 0 {
            earlier_heading
                + estimate_tokens(
                    &omission_line(&earlier_quotes, self.seeded_dropped, EARLIER_WHAT),
                    rc,
                )
                + 1
        } else {
            0
        };
        if guaranteed != 0 {
            // The share is the section's ceiling when the ledger is large; in
            // a small one the ceiling holds the guaranteed tokens at least, on
            // top of the heading and the omission line.
            earlier_cap = earlier_cap.max(earlier_floor + guaranteed);
        }
        if earlier_floor > earlier_cap {
            earlier_floor = 0;
        }
        let mut available = 0.max(room - earlier_floor);
        let operator_lines = own_quote_lines(&own_quotes, self.operator_dropped, rc, available);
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
        let mut kept: Vec<Vec<usize>> = Vec::with_capacity(present.len());
        let mut spent_sections = 0i64;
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
            chosen.sort_unstable();
            kept.push(chosen);
            spent_sections += used;
        }
        // Earlier runs' quotes take what this run's values left unused, up
        // to their share; the heading is paid out of that room too.
        let earlier_room =
            earlier_cap.min(available + earlier_floor - spent_sections) - earlier_heading;
        let earlier_lines =
            if (!earlier_quotes.is_empty() || self.seeded_dropped != 0) && earlier_room > 0 {
                earlier_quote_lines(&earlier_quotes, self.seeded_dropped, rc, earlier_room)
            } else {
                Vec::new()
            };
        let mut out = vec![header];
        if !earlier_lines.is_empty() {
            out.push(format!("## {earlier_title}"));
            out.extend(earlier_lines);
        }
        if !operator_lines.is_empty() {
            out.push(format!("## {operator_title}"));
            out.extend(operator_lines);
        }
        for (index, (title, lines, _)) in present.iter().enumerate() {
            let chosen = &kept[index];
            if chosen.is_empty() {
                continue;
            }
            let omitted = lines.len() - chosen.len();
            out.push(if omitted > 0 {
                format!("## {title} ({omitted} omitted)")
            } else {
                format!("## {title}")
            });
            out.extend(chosen.iter().map(|p| lines[*p].clone()));
        }
        out.push(CLOSE_TAG.to_string());
        out.join("\n")
    }
}

/// A float as a JSON number, the way Python's `json` writes it.
fn float_value(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// The quotes within `room` tokens: newest kept whole first (`_fit_quotes`).
/// Returns the lines, oldest first, and the omitted quotes.
pub fn fit_quotes<'q>(
    quotes: &[&'q OperatorQuote],
    rc: &LoopConstants,
    room: i64,
) -> (Vec<String>, Vec<&'q OperatorQuote>) {
    let mut lines = Vec::new();
    let mut used = 0;
    let mut full = false;
    let mut omitted: Vec<&OperatorQuote> = Vec::new();
    for quote in quotes.iter().rev().copied() {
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
    (lines, omitted)
}

/// The line that names the quotes not shown and where their text is
/// (`_omission_line`).
pub fn omission_line(omitted: &[&OperatorQuote], dropped: i64, what: &str) -> String {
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
    if dropped != 0 {
        sources.insert(TRANSCRIPT_SOURCE.to_string());
    }
    let sources: Vec<String> = sources.into_iter().collect();
    format!(
        "- [{} {what} omitted for room — full text in {}]",
        (omitted.len() as i64).saturating_add(dropped),
        sources.join(", ")
    )
}

/// The line that ends a quote of a reply the seed carried in cut
/// (`_masked_reply_cut_note`).
pub fn masked_reply_cut_note(characters: &str) -> String {
    format!(
        "[cut here: the reply was {characters} characters long, and only the part above is kept]"
    )
}

/// What the omission line of this run's quotes calls them.
const OWN_WHAT: &str = "earlier message(s) of the operator's words";
/// What the omission line of earlier runs' quotes calls them
/// (`_EARLIER_WHAT`).
pub const EARLIER_WHAT: &str = "message(s) of the operator's words from earlier runs";

/// This run's quotes within `room` tokens, with a line for the ones not
/// shown (`_own_quote_lines`).
pub fn own_quote_lines(
    quotes: &[&OperatorQuote],
    dropped: i64,
    rc: &LoopConstants,
    room: i64,
) -> Vec<String> {
    let (mut lines, omitted) = fit_quotes(quotes, rc, room);
    if !omitted.is_empty() || dropped != 0 {
        lines.insert(0, omission_line(&omitted, dropped, OWN_WHAT));
    }
    lines
}

/// Earlier runs' quotes, and the line for those not shown, all within
/// `room` tokens (`_earlier_quote_lines`).
pub fn earlier_quote_lines(
    quotes: &[&OperatorQuote],
    dropped: i64,
    rc: &LoopConstants,
    room: i64,
) -> Vec<String> {
    let (lines, omitted) = fit_quotes(quotes, rc, room);
    if omitted.is_empty() && dropped == 0 {
        return lines;
    }
    let reserve = estimate_tokens(&omission_line(quotes, dropped, EARLIER_WHAT), rc) + 1;
    if room < reserve {
        return Vec::new();
    }
    let (mut lines, omitted) = fit_quotes(quotes, rc, room - reserve);
    lines.insert(0, omission_line(&omitted, dropped, EARLIER_WHAT));
    lines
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

/// Whether a session seed carried this message in from an earlier run
/// (`is_seeded_message`).
pub fn is_seeded_message(message: &Message) -> bool {
    message.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY) == Some(&Value::Bool(true))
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
pub fn ledger_from_history<'a>(
    history: impl IntoIterator<Item = &'a Message>,
) -> Result<Ledger, LedgerValueError> {
    let mut merged = Ledger::default();
    for message in history {
        if is_ledger(message) {
            let state = message
                .metadata
                .get(LEDGER_METADATA_KEY)
                .cloned()
                .unwrap_or(Value::Null);
            let mut held = Ledger::from_dict(&state)?;
            if is_seeded_message(message) {
                // Carried in by a session seed: what it holds was recorded by
                // an earlier run, whatever it was when that run wrote it.
                held.as_earlier_run();
            }
            merged.merge(&held);
        }
    }
    Ok(merged)
}

/// The ledger as a user-role message carrying its own state, or `None` when
/// empty (`ledger_message`). A ledger read only from messages a session seed
/// carried in is tagged as seeded too.
pub fn ledger_message(ledger: &Ledger, rc: &LoopConstants) -> Option<Message> {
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
    if !ledger.own_content {
        message.metadata.insert(
            SESSION_HISTORY_SEED_METADATA_KEY.to_string(),
            Value::Bool(true),
        );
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
