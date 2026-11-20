// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/context_window.py @ 0e80b0c.
//!
//! How much a model can hold, from the first source that knows: the
//! server's own listing (a probe the host supplies), a catalogue in the
//! models.dev shape, a table of model-family patterns, and a refusal that
//! stated the limit (which wins when it is smaller).
//!
//! Listings and catalogues are JSON ([`serde_json::Value`]); the functions
//! that pick rows out of a listing answer with indices, so a host that keeps
//! its own objects hands back the very row it passed. [`ResolverState`] is
//! the resolver's caches and decisions; the probe and the per-model lock
//! belong to whoever awaits the probe (the binding, or a Rust host).

use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value};

use crate::json_utils::pystr::is_py_space;

/// The range a context window is believed in (`_SMALLEST_WINDOW`,
/// `_LARGEST_WINDOW`).
pub const SMALLEST_WINDOW: i64 = 1_000;
/// The largest window a source may report and be believed.
pub const LARGEST_WINDOW: i64 = 100_000_000;
/// `ttl_seconds` and `miss_ttl_seconds` of the resolver when none is given.
pub const DEFAULT_TTL_SECONDS: f64 = 24.0 * 3600.0;
/// How long a probe that found no window is remembered, in seconds.
pub const DEFAULT_MISS_TTL_SECONDS: f64 = 600.0;

/// `WindowSource`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WindowSource {
    /// The provider reported it.
    Provider,
    /// The host's catalogue gave it.
    Catalogue,
    /// The bundled table of known models gave it.
    Table,
    /// A context-window refusal of the provider stated it.
    Refusal,
}

impl WindowSource {
    /// The source's name (`provider`, `catalogue`, `table`, `refusal`).
    pub fn as_str(self) -> &'static str {
        match self {
            WindowSource::Provider => "provider",
            WindowSource::Catalogue => "catalogue",
            WindowSource::Table => "table",
            WindowSource::Refusal => "refusal",
        }
    }
}

/// `FoundWindow`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundWindow {
    /// The window, in tokens.
    pub tokens: i64,
    /// Where it was read, for logs.
    pub detail: String,
}

/// `ResolvedWindow`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedWindow {
    /// The window, in tokens.
    pub tokens: i64,
    /// Which source gave it.
    pub source: WindowSource,
    /// Where it was read, for logs.
    pub detail: String,
}

/// A value `plausible_window` is asked about, as Python types it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Candidate {
    /// A `bool`, which is never a window.
    Bool,
    /// An `int`.
    Int(i128),
    /// An `int` past `i128`; only its sign matters.
    HugeInt,
    /// A `float`.
    Float(f64),
    /// A `str` whose `strip()` is all digits, already read as a number
    /// (`None` when it is too long to be one).
    DigitText(Option<i128>),
    /// Anything else.
    Other,
}

fn in_range(value: i128) -> Option<i64> {
    (i128::from(SMALLEST_WINDOW)..=i128::from(LARGEST_WINDOW))
        .contains(&value)
        .then(|| i64::try_from(value).expect("in range"))
}

/// `plausible_window(value)`.
pub fn plausible_window(value: &Candidate) -> Option<i64> {
    match value {
        Candidate::Int(n) | Candidate::DigitText(Some(n)) => in_range(*n),
        Candidate::Float(f) if f.is_finite() => {
            if *f >= SMALLEST_WINDOW as f64 && *f <= LARGEST_WINDOW as f64 {
                Some(f.trunc() as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `str.strip()`.
pub fn py_strip(text: &str) -> &str {
    text.trim_matches(|c: char| is_py_space(u32::from(c)))
}

/// `int(text)` of a text of ASCII digits; Unicode decimal digits other than
/// ASCII are read by the binding, which asks Python.
fn ascii_digits(text: &str) -> Option<Option<i128>> {
    let text = py_strip(text);
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(text.parse::<i128>().ok())
}

/// A JSON value as a [`Candidate`].
pub fn candidate_of_json(value: Option<&Value>) -> Candidate {
    match value {
        Some(Value::Bool(_)) => Candidate::Bool,
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Candidate::Int(i128::from(i))
            } else if let Some(u) = n.as_u64() {
                Candidate::Int(i128::from(u))
            } else {
                n.as_f64().map_or(Candidate::Other, Candidate::Float)
            }
        }
        Some(Value::String(text)) => match ascii_digits(text) {
            Some(number) => Candidate::DigitText(number),
            None => Candidate::Other,
        },
        _ => Candidate::Other,
    }
}

// Refusals ---------------------------------------------------------------------

/// The phrasings of `_STATED_WINDOW`, as Python writes them, in order.
pub const STATED_WINDOW_PATTERNS: [&str; 5] = [
    r"maximum context length is (\d+)",
    r"tokens?\s*>\s*(\d+)\s*maximum",
    r"available context size \((\d+) tokens?\)",
    r"maximum number of tokens allowed \((\d+)\)",
    r"context length of (?:only )?(\d+) tokens",
];

static STATED_WINDOW: LazyLock<Vec<crate::runtime::text_analysis::pyre::Regex>> =
    LazyLock::new(|| {
        STATED_WINDOW_PATTERNS
            .iter()
            .map(|pattern| {
                crate::runtime::text_analysis::pyre::compile(pattern, true).expect("valid pattern")
            })
            .collect()
    });

/// `stated_window(text)`. Python's `\d` and `\s` are Unicode-aware, as the
/// `regex` crate's are; a captured run of digits other than ASCII is read
/// as Python's `int` reads it.
pub fn stated_window(text: &str) -> Option<i64> {
    for pattern in STATED_WINDOW.iter() {
        if let Some(found) = pattern.captures(text) {
            let digits: Option<String> = found[1]
                .chars()
                .map(|c| decimal_value(c).map(|d| char::from(b'0' + d)))
                .collect();
            let number = digits.and_then(|d| d.parse::<i128>().ok());
            return number.and_then(in_range);
        }
    }
    None
}

/// The value of a Unicode decimal digit (`Nd`): every block of them is ten
/// consecutive code points starting at a zero.
fn decimal_value(c: char) -> Option<u8> {
    if let Some(d) = c.to_digit(10) {
        return Some(d as u8);
    }
    // The zeros of the `Nd` blocks the `regex` crate's `\d` matches.
    const ZEROS: &[u32] = &[
        0x660, 0x6F0, 0x7C0, 0x966, 0x9E6, 0xA66, 0xAE6, 0xB66, 0xBE6, 0xC66, 0xCE6, 0xD66, 0xDE6,
        0xE50, 0xED0, 0xF20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90,
        0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0,
        0xFF10, 0x104A0, 0x10D30, 0x11066, 0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0,
        0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0, 0x16A60, 0x16AC0,
        0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140, 0x1E2F0, 0x1E950, 0x1FBF0,
    ];
    let cp = u32::from(c);
    ZEROS
        .iter()
        .find(|zero| (**zero..**zero + 10).contains(&cp))
        .map(|zero| (cp - zero) as u8)
}

// Listings ---------------------------------------------------------------------

/// `ENTRY_FIELDS`: where each server puts the window, most specific first.
pub const ENTRY_FIELDS: [&[&str]; 10] = [
    &["loaded_context_length"],
    &["max_model_len"],
    &["context_length"],
    &["top_provider", "context_length"],
    &["context_window"],
    &["max_context_length"],
    &["max_input_tokens"],
    &["inputTokenLimit"],
    &["input_token_limit"],
    &["limit", "context"],
];

/// `window_from_entry(entry)`.
pub fn window_from_entry(entry: &Value) -> Option<i64> {
    let Value::Object(_) = entry else {
        return None;
    };
    for path in ENTRY_FIELDS {
        let mut node = Some(entry);
        for key in path {
            node = match node {
                Some(Value::Object(map)) => map.get(*key),
                _ => None,
            };
        }
        if let Some(tokens) = plausible_window(&candidate_of_json(node)) {
            return Some(tokens);
        }
    }
    None
}

/// `listing_rows(payload)`: the indices of the rows (the dict entries of
/// `data`, of `models`, or of a bare list).
pub fn listing_rows(payload: &Value) -> Vec<usize> {
    let rows = match payload {
        Value::Array(rows) => Some(rows),
        Value::Object(map) => match map.get("data") {
            Some(Value::Array(rows)) => Some(rows),
            _ => match map.get("models") {
                Some(Value::Array(rows)) => Some(rows),
                _ => None,
            },
        },
        _ => None,
    };
    rows.map(|rows| {
        rows.iter()
            .enumerate()
            .filter(|(_, row)| row.is_object())
            .map(|(index, _)| index)
            .collect()
    })
    .unwrap_or_default()
}

/// Python's truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `str(value)` of a JSON value, as Python writes the objects `json.loads`
/// gives.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if !n.is_i64() && !n.is_u64() => crate::contracts::config::python_float_repr(f),
            _ => n.to_string(),
        },
        other => crate::json_utils::encode::dumps_serde(other, Default::default()),
    }
}

/// `entry_id(entry)`.
pub fn entry_id(entry: &Map<String, Value>) -> String {
    let raw = ["id", "slug", "model", "name"]
        .iter()
        .find_map(|key| entry.get(*key).filter(|v| truthy(v)))
        .map(py_str)
        .unwrap_or_default();
    let stripped = py_strip(&raw);
    stripped
        .strip_prefix("models/")
        .unwrap_or(stripped)
        .to_owned()
}

/// `str.lower()` (full case mapping, as Python's).
fn lower(text: &str) -> String {
    text.to_lowercase()
}

/// `text.rsplit("/", 1)[-1]`.
pub fn last_segment(text: &str) -> &str {
    text.rsplit_once('/').map_or(text, |(_, last)| last)
}

/// `find_entry(rows, model)`: the index of the row for `model`, the exact
/// id first. Rows are keyed by id, a later row replacing an earlier one of
/// the same id where it stood (a dict comprehension).
pub fn find_entry(rows: &[&Map<String, Value>], model: &str) -> Option<usize> {
    let stripped = py_strip(model);
    let wanted = stripped.strip_prefix("models/").unwrap_or(stripped);
    let mut by_id: IndexMap<String, usize> = IndexMap::new();
    for (index, row) in rows.iter().enumerate() {
        by_id.insert(entry_id(row), index);
    }
    if let Some(index) = by_id.get(wanted) {
        return Some(*index);
    }
    let lowered = lower(wanted);
    let bare = last_segment(&lowered);
    for (key, index) in &by_id {
        let key = lower(key);
        if key == lowered || last_segment(&key) == bare {
            return Some(*index);
        }
    }
    None
}

/// `normalized_model(model)`.
pub fn normalized_model(model: &str) -> String {
    let lowered = lower(py_strip(model));
    let name = last_segment(&lowered);
    name.split_once(':')
        .map_or(name, |(head, _)| head)
        .to_owned()
}

// Table and catalogue ----------------------------------------------------------

/// `fnmatch.translate(pattern)` as a regex matching the whole name.
pub fn fnmatch_regex(pattern: &str) -> Regex {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::from("(?s)^");
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '*' => {
                while i < chars.len() && chars[i] == '*' {
                    i += 1;
                }
                out.push_str(".*");
            }
            '?' => out.push('.'),
            '[' => {
                let mut j = i;
                if j < chars.len() && chars[j] == '!' {
                    j += 1;
                }
                if j < chars.len() && chars[j] == ']' {
                    j += 1;
                }
                while j < chars.len() && chars[j] != ']' {
                    j += 1;
                }
                if j >= chars.len() {
                    out.push_str("\\[");
                } else {
                    let mut body: String = chars[i..j].iter().collect();
                    i = j + 1;
                    let negate = body.starts_with('!');
                    if negate {
                        body.remove(0);
                    }
                    let mut set = String::new();
                    for ch in body.chars() {
                        match ch {
                            '\\' | '[' | ']' | '^' | '&' | '~' => {
                                set.push('\\');
                                set.push(ch);
                            }
                            _ => set.push(ch),
                        }
                    }
                    if set.is_empty() {
                        // `[!]` matches any one character; `[]` nothing.
                        out.push_str(if negate { "." } else { "[^\\s\\S]" });
                    } else {
                        out.push('[');
                        if negate {
                            out.push('^');
                        }
                        out.push_str(&set);
                        out.push(']');
                    }
                }
            }
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    // `$` without MULTILINE also matches before a final newline in Python;
    // a model id carries none after `normalized_model` strips it.
    Regex::new(&out).unwrap_or_else(|_| Regex::new("[^\\s\\S]").expect("valid pattern"))
}

/// `WindowTable`.
#[derive(Clone, Debug)]
pub struct WindowTable {
    rows: Vec<(String, i64, Regex)>,
}

impl WindowTable {
    /// `WindowTable(patterns)`: the plausible rows, most specific first (a
    /// stable sort, as Python's).
    pub fn new(patterns: impl IntoIterator<Item = (String, Option<i64>)>) -> Self {
        let mut rows: Vec<(String, i64, Regex)> = patterns
            .into_iter()
            .filter_map(|(key, tokens)| {
                let key = lower(&key);
                tokens.map(|tokens| {
                    let regex = fnmatch_regex(&key);
                    (key, tokens, regex)
                })
            })
            .collect();
        rows.sort_by_key(|(key, _, _)| {
            std::cmp::Reverse(key.chars().filter(|c| *c != '*' && *c != '?').count())
        });
        Self { rows }
    }

    /// A table of a JSON mapping (`[windows]` of a TOML file, read as JSON).
    pub fn from_json(windows: &Map<String, Value>) -> Self {
        Self::new(windows.iter().map(|(key, value)| {
            (
                key.clone(),
                plausible_window(&candidate_of_json(Some(value))),
            )
        }))
    }

    /// The patterns and windows, in lookup order.
    pub fn rows(&self) -> impl Iterator<Item = (&str, i64)> {
        self.rows
            .iter()
            .map(|(key, tokens, _)| (key.as_str(), *tokens))
    }

    /// The window of `model`, when the table knows it.
    pub fn lookup(&self, model: &str) -> Option<i64> {
        let name = normalized_model(model);
        if name.is_empty() {
            return None;
        }
        self.rows
            .iter()
            .find(|(_, _, regex)| regex.is_match(&name))
            .map(|(_, tokens, _)| *tokens)
    }
}

/// `windows_from_catalogue(catalogue)`. Keys come out in the order they were
/// first seen; a model's two keys (as listed and without the vendor) are
/// visited as Python visits a two-element set of strings, whose order is the
/// hash's, so only the mapping (not its order) is the reference's.
pub fn windows_from_catalogue(catalogue: &Map<String, Value>) -> IndexMap<String, i64> {
    let mut seen: IndexMap<String, IndexMap<i64, usize>> = IndexMap::new();
    for provider in catalogue.values() {
        let Some(Value::Object(models)) = provider.as_object().and_then(|p| p.get("models")) else {
            continue;
        };
        for (model_id, model) in models {
            let Value::Object(model) = model else {
                continue;
            };
            let mut entry = Map::new();
            entry.insert(
                "limit".into(),
                model.get("limit").cloned().unwrap_or(Value::Null),
            );
            let Some(tokens) = window_from_entry(&Value::Object(entry)) else {
                continue;
            };
            for key in catalogue_keys(model_id) {
                *seen.entry(key).or_default().entry(tokens).or_default() += 1;
            }
        }
    }
    most_common(seen)
}

/// The windows of each model id by how many hosts list each one: the most
/// common wins and a tie goes to the smaller (`max(counts, key=lambda t:
/// (counts[t], -t))`).
pub fn most_common(seen: IndexMap<String, IndexMap<i64, usize>>) -> IndexMap<String, i64> {
    seen.into_iter()
        .map(|(key, counts)| {
            let mut best: Option<(i64, usize)> = None;
            for (tokens, count) in counts {
                let better = match best {
                    None => true,
                    Some((best_tokens, best_count)) => {
                        (count, -tokens) > (best_count, -best_tokens)
                    }
                };
                if better {
                    best = Some((tokens, count));
                }
            }
            (key, best.expect("at least one count").0)
        })
        .collect()
}

/// The two keys a catalogue lists a model under: as listed (lowered) and
/// without its vendor, once when they are the same.
pub fn catalogue_keys(model_id: &str) -> Vec<String> {
    let lowered = lower(model_id);
    let bare = last_segment(&lowered).to_owned();
    if bare == lowered {
        vec![lowered]
    } else {
        vec![lowered, bare]
    }
}

/// `WindowCatalogue`.
#[derive(Clone, Debug, Default)]
pub struct WindowCatalogue {
    windows: HashMap<String, i64>,
}

impl WindowCatalogue {
    /// `WindowCatalogue(windows)`; a later key that lowers to an earlier one
    /// replaces it.
    pub fn new(windows: impl IntoIterator<Item = (String, i64)>) -> Self {
        Self {
            windows: windows
                .into_iter()
                .map(|(key, tokens)| (lower(&key), tokens))
                .collect(),
        }
    }

    /// A catalogue of the windows `catalogue` maps model names to; values that are not plausible
    /// windows are skipped.
    pub fn from_mapping(catalogue: &Map<String, Value>) -> Self {
        Self::new(windows_from_catalogue(catalogue))
    }

    /// `lookup(model)`: a zero window counts as unknown, as `or` does.
    pub fn lookup(&self, model: &str) -> Option<i64> {
        let lowered = lower(py_strip(model));
        let get = |key: &str| self.windows.get(key).copied().filter(|t| *t != 0);
        get(&lowered)
            .or_else(|| get(last_segment(&lowered)))
            .or_else(|| get(&normalized_model(model)))
    }
}

// The order ----------------------------------------------------------------

/// `decide(provider=, catalogue=, table=, refused=)`.
pub fn decide(
    provider: Option<&FoundWindow>,
    catalogue: Option<i64>,
    table: Option<i64>,
    refused: Option<i64>,
) -> Option<ResolvedWindow> {
    let base = if let Some(found) = provider {
        Some(ResolvedWindow {
            tokens: found.tokens,
            source: WindowSource::Provider,
            detail: found.detail.clone(),
        })
    } else if let Some(tokens) = catalogue {
        Some(ResolvedWindow {
            tokens,
            source: WindowSource::Catalogue,
            detail: String::new(),
        })
    } else {
        table.map(|tokens| ResolvedWindow {
            tokens,
            source: WindowSource::Table,
            detail: String::new(),
        })
    };
    match refused {
        Some(refused) if base.as_ref().is_none_or(|b| refused < b.tokens) => Some(ResolvedWindow {
            tokens: refused,
            source: WindowSource::Refusal,
            detail: String::new(),
        }),
        _ => base,
    }
}

/// Why a resolver was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ttl_seconds and miss_ttl_seconds must be positive")]
pub struct TtlError;

/// `_Cached`: a probe's answer and when it expires.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Cached {
    /// What the probe found; `None` is a miss.
    pub found: Option<FoundWindow>,
    /// When the answer expires, on the resolver's clock.
    pub expires_at: f64,
}

/// The caches of `ContextWindowResolver` and its decisions. The probe, the
/// clock and the per-model lock are the caller's: [`Self::needs_probe`]
/// says whether to ask, [`Self::store_probe`] keeps the answer.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ResolverState {
    /// The host's catalogue of windows, when it gave one.
    pub catalogue: Option<WindowCatalogue>,
    /// The bundled table of known models, when it is consulted.
    pub table: Option<WindowTable>,
    ttl: f64,
    miss_ttl: f64,
    probed: HashMap<String, Cached>,
    refused: IndexMap<String, i64>,
    resolved: HashMap<String, ResolvedWindow>,
}

impl ResolverState {
    /// A resolver over `catalogue` and `table` with empty caches.
    pub fn new(
        catalogue: Option<WindowCatalogue>,
        table: Option<WindowTable>,
        ttl_seconds: f64,
        miss_ttl_seconds: f64,
    ) -> Result<Self, TtlError> {
        // `ttl <= 0 or miss <= 0`: a NaN passes, as in Python.
        if ttl_seconds <= 0.0 || miss_ttl_seconds <= 0.0 {
            return Err(TtlError);
        }
        Ok(Self {
            catalogue,
            table,
            ttl: ttl_seconds,
            miss_ttl: miss_ttl_seconds,
            probed: HashMap::new(),
            refused: IndexMap::new(),
            resolved: HashMap::new(),
        })
    }

    /// Whether `resolve` asks the probe: no answer cached, or a stale one.
    pub fn needs_probe(&self, model: &str, now: f64) -> bool {
        self.probed
            .get(model)
            .is_none_or(|cached| cached.expires_at <= now)
    }

    /// Keep a probe's answer (already checked by [`accept_probe`]) as of
    /// `now`.
    pub fn store_probe(&mut self, model: &str, found: Option<FoundWindow>, now: f64) {
        let ttl = if found.is_some() {
            self.ttl
        } else {
            self.miss_ttl
        };
        self.probed.insert(
            model.to_owned(),
            Cached {
                found,
                expires_at: now + ttl,
            },
        );
    }

    /// `known(model)`.
    pub fn known(&self, model: &str) -> Option<i64> {
        match self.resolved.get(model) {
            Some(resolved) => Some(resolved.tokens),
            None => self.refused.get(model).copied(),
        }
    }

    /// `remember_refusal(model, tokens)`: whether the window held changed.
    pub fn remember_refusal(&mut self, model: &str, tokens: i64) -> bool {
        let replaced = match self.refused.get(model) {
            Some(held) if tokens >= *held => false,
            _ => {
                self.refused.insert(model.to_owned(), tokens);
                true
            }
        };
        self.decide(model);
        replaced
    }

    /// `learned()`.
    pub fn learned(&self) -> IndexMap<String, i64> {
        self.refused.clone()
    }

    /// `forget(model)`.
    pub fn forget(&mut self, model: &str) {
        self.probed.remove(model);
        self.refused.shift_remove(model);
        self.resolved.remove(model);
    }

    /// `_decide(model)`.
    pub fn decide(&mut self, model: &str) -> Option<ResolvedWindow> {
        let found = self.probed.get(model).and_then(|c| c.found.clone());
        let resolved = decide(
            found.as_ref(),
            self.catalogue.as_ref().and_then(|c| c.lookup(model)),
            self.table.as_ref().and_then(|t| t.lookup(model)),
            self.refused.get(model).copied(),
        );
        match &resolved {
            None => {
                self.resolved.remove(model);
            }
            Some(resolved) => {
                self.resolved.insert(model.to_owned(), resolved.clone());
            }
        }
        resolved
    }
}

/// `_ask`'s check of a probe's answer: one that is not a plausible window
/// counts as a miss.
pub fn accept_probe(found: Option<FoundWindow>) -> Option<FoundWindow> {
    found.filter(|f| plausible_window(&Candidate::Int(i128::from(f.tokens))).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_refusal_states_its_window() {
        assert_eq!(
            stated_window("prompt is too long: 210582 tokens > 200000 maximum"),
            Some(200_000)
        );
        assert_eq!(stated_window("MAXIMUM context length is 12 tokens"), None);
        assert_eq!(stated_window("rate limit exceeded"), None);
    }

    #[test]
    fn listing_entries_and_rows() {
        assert_eq!(
            window_from_entry(
                &json!({"id": "m", "loaded_context_length": 8192, "max_context_length": 131072})
            ),
            Some(8192)
        );
        assert_eq!(
            window_from_entry(&json!({"id": "m", "max_context_length": " 65536 "})),
            Some(65536)
        );
        assert_eq!(
            window_from_entry(&json!({"id": "m", "context_length": true})),
            None
        );
        assert_eq!(listing_rows(&json!({"data": [{"id": "a"}, 1]})), [0]);
        let rows =
            json!([{"id": "vendor/Model-A"}, {"name": "models/gemini-x"}, {"slug": "other"}]);
        let rows: Vec<&Map<String, Value>> = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r.as_object().unwrap())
            .collect();
        assert_eq!(find_entry(&rows, "model-a"), Some(0));
        assert_eq!(find_entry(&rows, "gemini-x"), Some(1));
        assert_eq!(find_entry(&rows, "missing"), None);
        assert_eq!(normalized_model(" Vendor/Model-A:latest "), "model-a");
    }

    #[test]
    fn the_most_specific_pattern_wins() {
        let table = WindowTable::from_json(
            json!({"family-*": 128_000, "family-large-*": 1_000_000, "bogus": 3})
                .as_object()
                .unwrap(),
        );
        assert_eq!(table.lookup("vendor/family-large-2:tag"), Some(1_000_000));
        assert_eq!(table.lookup("family-small"), Some(128_000));
        assert_eq!(table.lookup(""), None);
        assert!(fnmatch_regex("a[!b]c").is_match("axc"));
        assert!(!fnmatch_regex("a[!b]c").is_match("abc"));
        assert!(fnmatch_regex("a[c").is_match("a[c"));
    }

    #[test]
    fn a_catalogue_takes_the_most_common_value() {
        let catalogue = json!({
            "host-a": {"models": {"vendor/model-a": {"limit": {"context": 128_000}}}},
            "host-b": {"models": {"model-a": {"limit": {"context": 128_000}}, "model-b": {"limit": {"context": 64_000}}}},
            "host-c": {"models": {"model-a": {"limit": {"context": 256_000}}, "model-b": {"limit": {"context": 32_000}}}},
            "broken": "not a provider",
        });
        let windows = windows_from_catalogue(catalogue.as_object().unwrap());
        assert_eq!(windows["model-a"], 128_000);
        assert_eq!(windows["vendor/model-a"], 128_000);
        assert_eq!(windows["model-b"], 32_000);
        assert_eq!(
            WindowCatalogue::new(windows).lookup("Vendor/Model-B:free"),
            Some(32_000)
        );
    }

    #[test]
    fn a_refusal_wins_only_when_smaller() {
        let found = FoundWindow {
            tokens: 131_072,
            detail: "listing".into(),
        };
        assert_eq!(
            decide(Some(&found), Some(1), None, Some(200_000))
                .unwrap()
                .source,
            WindowSource::Provider
        );
        assert_eq!(
            decide(Some(&found), None, None, Some(8_192))
                .unwrap()
                .source,
            WindowSource::Refusal
        );
        assert_eq!(decide(None, None, None, None), None);
        let mut state = ResolverState::new(None, None, 100.0, 10.0).unwrap();
        assert!(state.needs_probe("m", 0.0));
        state.store_probe("m", None, 0.0);
        assert!(!state.needs_probe("m", 5.0));
        assert!(state.needs_probe("m", 10.0));
        assert!(state.remember_refusal("m", 8_000));
        assert!(!state.remember_refusal("m", 9_000));
        assert_eq!(state.known("m"), Some(8_000));
        state.forget("m");
        assert_eq!(state.known("m"), None);
    }
}
