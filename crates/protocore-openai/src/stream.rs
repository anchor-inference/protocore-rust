// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/stream.py @ bd26cea:
//! turning a chat-completions SSE stream into the core's [`ProviderDelta`]
//! envelopes, plus the line splitting of `httpx` (`LineDecoder`,
//! `aiter_lines`) the reference reads the body through.
//!
//! The parsing is split from the transport so it is tested on recorded
//! streams: the lines a server sent go in, the deltas the loop would see come
//! out.

use std::collections::{BTreeMap, HashMap};

use protocore::contracts::llm::{FinishReason, ProviderDelta, ProviderDeltaKind};
use protocore::json_utils::{PartialJSONParser, PyStr};
use protocore::providers::text_tool_calls::{
    DEFAULT_HOLD_LIMIT, DsmlGrammar, TextToolCallGuard, dsml_guard, py_strip,
};
use serde_json::{Map, Number, Value};
use uuid::Uuid;

use crate::spec::TextGrammar;
use crate::util::{as_int, json_loads, truthy};

/// `map_finish`: the core's finish reason for the server's; an unknown one
/// reads as a plain stop.
pub fn map_finish(reason: Option<&str>) -> FinishReason {
    match reason.filter(|reason| !reason.is_empty()).unwrap_or("stop") {
        "tool_calls" | "function_call" | "tool_use" => FinishReason::ToolUse,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

// Lines ----------------------------------------------------------------------

/// `UTF-8` decoding with `errors="replace"`, one chunk at a time
/// (`httpx`'s `TextDecoder`).
#[derive(Debug, Default)]
pub struct Utf8Decoder {
    pending: Vec<u8>,
}

impl Utf8Decoder {
    /// Decodes one chunk; a multi-byte character cut by the chunk's end waits for the next one.
    pub fn decode(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut out = String::new();
        let mut rest = std::mem::take(&mut self.pending);
        loop {
            match std::str::from_utf8(&rest) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(error) => {
                    let (valid, tail) = rest.split_at(error.valid_up_to());
                    out.push_str(std::str::from_utf8(valid).unwrap_or(""));
                    match error.error_len() {
                        Some(skip) => {
                            out.push('\u{fffd}');
                            rest = tail[skip..].to_vec();
                        }
                        None => {
                            self.pending = tail.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// The end of the body: a cut-off sequence is one replacement character.
    pub fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            String::new()
        } else {
            self.pending.clear();
            "\u{fffd}".to_owned()
        }
    }
}

const NEWLINE_CHARS: &[char] = &[
    '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
];

/// `str.splitlines()`: the text cut at every line boundary, `\r\n` being one.
fn splitlines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if NEWLINE_CHARS.contains(&c) {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            lines.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// `httpx`'s `LineDecoder`: lines out of text that arrives in pieces.
#[derive(Debug, Default)]
pub struct LineDecoder {
    buffer: Vec<String>,
    /// The bytes of `buffer`, the unfinished line.
    buffered: usize,
    trailing_cr: bool,
}

impl LineDecoder {
    /// Takes a piece of text and returns the lines it completed.
    pub fn decode(&mut self, text: &str) -> Vec<String> {
        let mut text = std::borrow::Cow::Borrowed(text);
        // A trailing `\r` is pushed into the next decode.
        if self.trailing_cr {
            text = std::borrow::Cow::Owned(format!("\r{text}"));
            self.trailing_cr = false;
        }
        if text.ends_with('\r') {
            self.trailing_cr = true;
            let cut = text.len() - 1;
            text = std::borrow::Cow::Owned(text[..cut].to_owned());
        }
        if text.is_empty() {
            return Vec::new();
        }
        let trailing_newline = text
            .chars()
            .last()
            .is_some_and(|c| NEWLINE_CHARS.contains(&c));
        let mut lines = splitlines(&text);
        if lines.len() == 1 && !trailing_newline {
            let piece = lines.swap_remove(0);
            self.buffered += piece.len();
            self.buffer.push(piece);
            return Vec::new();
        }
        if !self.buffer.is_empty() {
            let first = lines.first().cloned().unwrap_or_default();
            let joined = self.buffer.concat() + &first;
            if lines.is_empty() {
                lines.push(joined);
            } else {
                lines[0] = joined;
            }
            self.buffer.clear();
            self.buffered = 0;
        }
        if !trailing_newline && let Some(last) = lines.pop() {
            self.buffered = last.len();
            self.buffer = vec![last];
        }
        lines
    }

    /// The bytes of the unfinished line held so far.
    pub fn buffered_len(&self) -> usize {
        self.buffered
    }

    /// Returns the unfinished last line, if any, once the body is over.
    pub fn flush(&mut self) -> Vec<String> {
        if self.buffer.is_empty() && !self.trailing_cr {
            return Vec::new();
        }
        let line = self.buffer.concat();
        self.buffer.clear();
        self.buffered = 0;
        self.trailing_cr = false;
        vec![line]
    }
}

/// Bytes of a body into lines, as `Response.aiter_lines` gives them.
#[derive(Debug, Default)]
pub struct BodyLines {
    text: Utf8Decoder,
    lines: LineDecoder,
}

impl BodyLines {
    /// Takes a chunk of the body and returns the lines it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let text = self.text.decode(chunk);
        if text.is_empty() {
            return Vec::new();
        }
        self.lines.decode(&text)
    }

    /// The bytes of the unfinished line held so far, a character cut by
    /// the last chunk's end included.
    pub fn buffered_len(&self) -> usize {
        self.lines.buffered_len() + self.text.pending.len()
    }

    /// The end of the body: the line still buffered.
    pub fn finish(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        let tail = self.text.finish();
        if !tail.is_empty() {
            out.extend(self.lines.decode(&tail));
        }
        out.extend(self.lines.flush());
        out
    }
}

// SSE ------------------------------------------------------------------------

/// What `sse_events` yields: the `data` of an event, or a comment line
/// (`None` in the reference).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SseItem {
    /// A comment line, a server's sign of life.
    Comment,
    /// The `data` of one event.
    Data(String),
}

/// `sse_events`: `data` lines joined with `\n` up to the blank line; a
/// comment is the only sign of life some servers give while a model thinks.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<String>,
    /// The bytes the event joined so far will have.
    buffered: usize,
}

impl SseDecoder {
    /// Takes one line; returns an item when the line closes an event.
    pub fn push_line(&mut self, line: &str) -> Option<SseItem> {
        if line.is_empty() {
            if self.buffer.is_empty() {
                return None;
            }
            self.buffered = 0;
            return Some(SseItem::Data(std::mem::take(&mut self.buffer).join("\n")));
        }
        if line.starts_with(':') {
            return Some(SseItem::Comment);
        }
        if let Some(data) = line.strip_prefix("data:") {
            let data = data.strip_prefix(' ').unwrap_or(data);
            self.buffered += data.len() + usize::from(!self.buffer.is_empty());
            self.buffer.push(data.to_owned());
        }
        None
    }

    /// The bytes of the event the lines so far have opened and not closed.
    pub fn buffered_len(&self) -> usize {
        self.buffered
    }

    /// The event the body ended in the middle of is still delivered.
    pub fn finish(&mut self) -> Option<SseItem> {
        if self.buffer.is_empty() {
            None
        } else {
            self.buffered = 0;
            Some(SseItem::Data(std::mem::take(&mut self.buffer).join("\n")))
        }
    }
}

// Usage ----------------------------------------------------------------------

/// The largest count a usage report may state: the I-JSON range
/// (`2**53 - 1`, RFC 7493), as for a resumed counter
/// (`resume::SNAPSHOT_NUMBER_LIMIT`). The reference counts in Python
/// integers; the engine counts in `i64`, and from counts within this range
/// every sum it makes (a total, a run's accumulated usage over 1 024 calls)
/// stays an `i64`.
pub const USAGE_COUNT_LIMIT: i64 = protocore::runtime::usage::USAGE_COUNT_LIMIT;

/// A usage count the server reported past [`USAGE_COUNT_LIMIT`]: the key and
/// the value as the server wrote it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the reply's usage {key} is {value}, past {USAGE_COUNT_LIMIT}, the largest count a native engine reads"
)]
#[non_exhaustive]
pub struct UsageOutOfRange {
    /// The usage key.
    pub key: String,
    /// The value, as written.
    pub value: String,
}

/// The most digits `int()` reads from a string (`sys.get_int_max_str_digits()`
/// by default): past it the reference's `int()` raises `ValueError` and `_int`
/// reads 0.
const INT_MAX_STR_DIGITS: usize = 4300;

/// `_int` over a JSON value: a non-negative count, 0 for anything that does
/// not read as one, and [`UsageOutOfRange`] for a count the reference would
/// read and the engine cannot hold.
fn count(key: &str, value: Option<&Value>) -> Result<i64, UsageOutOfRange> {
    let past = |shown: String| UsageOutOfRange {
        key: key.to_owned(),
        value: shown,
    };
    let n = match value {
        Some(Value::Bool(_) | Value::Null) | None => 0,
        Some(Value::Number(number)) => match number.as_i64() {
            Some(i) => i,
            None => match number.as_u64() {
                Some(u) => return Err(past(u.to_string())),
                None => match number.as_f64() {
                    Some(f) if f.is_finite() => {
                        let whole = f.trunc();
                        if whole > USAGE_COUNT_LIMIT as f64 {
                            return Err(past(number.to_string()));
                        }
                        whole.max(0.0) as i64
                    }
                    _ => 0,
                },
            },
        },
        Some(Value::String(text)) => {
            let literal = py_strip(text).replace('_', "");
            match literal.parse::<i64>() {
                Ok(n) => n,
                Err(_) => {
                    let digits = literal.strip_prefix('+').unwrap_or(&literal);
                    if !digits.is_empty()
                        && digits.len() <= INT_MAX_STR_DIGITS
                        && digits.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Err(past(text.clone()));
                    }
                    0
                }
            }
        }
        Some(_) => 0,
    };
    if n > USAGE_COUNT_LIMIT {
        return Err(past(n.to_string()));
    }
    Ok(n.max(0))
}

/// `a or b or c`: the first truthy value, else the last.
fn first_truthy<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value> {
    for value in values {
        if value.is_some_and(truthy) {
            return *value;
        }
    }
    values.last().copied().flatten()
}

fn number(n: i64) -> Value {
    Value::Number(Number::from(n))
}

/// `normalize_usage`: the usage shapes chat-completions servers send, onto
/// the keys the core reads.
///
/// `input_tokens` is the whole prompt, cached part included, which is what
/// the OpenAI shape's `prompt_tokens` already means. An Anthropic-shaped
/// count (no `prompt_tokens`, the cache named by `cache_read_input_tokens`
/// or `cache_creation_input_tokens`) leaves the cache out of its input, so
/// it is summed up to the whole prompt here.
pub fn normalize_usage(raw: &Map<String, Value>) -> Result<Map<String, Value>, UsageOutOfRange> {
    let mut prompt = count(
        "prompt_tokens",
        first_truthy(&[raw.get("prompt_tokens"), raw.get("input_tokens")]),
    )?;
    let completion = count(
        "completion_tokens",
        first_truthy(&[raw.get("completion_tokens"), raw.get("output_tokens")]),
    )?;
    let details = first_truthy(&[raw.get("prompt_tokens_details")]);
    let cached_in_details = match details {
        Some(Value::Object(map)) => map.get("cached_tokens"),
        _ => None,
    };
    let cache_hit = count(
        "cached_tokens",
        first_truthy(&[
            raw.get("prompt_cache_hit_tokens"),
            cached_in_details,
            raw.get("cache_read_input_tokens"),
        ]),
    )?;
    let cache_write = count(
        "cache_creation_input_tokens",
        raw.get("cache_creation_input_tokens"),
    )?;
    if !raw.contains_key("prompt_tokens")
        && (raw.contains_key("cache_read_input_tokens")
            || raw.contains_key("cache_creation_input_tokens"))
    {
        // Each within the limit: the sum of three is an `i64`.
        prompt += count(
            "cache_read_input_tokens",
            raw.get("cache_read_input_tokens"),
        )? + cache_write;
    }
    let reasoning = match first_truthy(&[raw.get("completion_tokens_details")]) {
        Some(Value::Object(map)) => count("reasoning_tokens", map.get("reasoning_tokens"))?,
        _ => 0,
    };
    // Both within the limit: their sum is an `i64` (the reference's sum).
    let total = match count("total_tokens", raw.get("total_tokens"))? {
        0 => prompt + completion,
        stated => stated,
    };
    let mut normalized = Map::new();
    normalized.insert("input_tokens".into(), number(prompt));
    normalized.insert("output_tokens".into(), number(completion));
    normalized.insert("cache_read_tokens".into(), number(cache_hit));
    normalized.insert("cache_read_input_tokens".into(), number(cache_hit));
    normalized.insert("cache_creation_input_tokens".into(), number(cache_write));
    normalized.insert("reasoning_tokens".into(), number(reasoning));
    normalized.insert("total_tokens".into(), number(total));
    if let Some(Value::Number(cost)) = raw.get("cost")
        && let Some(cost) = cost.as_f64().and_then(Number::from_f64)
    {
        normalized.insert("cost_usd".into(), Value::Number(cost));
    }
    Ok(normalized)
}

// Assembler ------------------------------------------------------------------

#[derive(Debug)]
struct OpenCall {
    call_id: String,
    name: String,
    arguments: String,
    started: bool,
    /// Its `tool_use_stop` went out before the stream ended.
    closed: bool,
}

/// What to build a [`StreamAssembler`] with.
#[derive(Clone, Debug)]
pub struct AssemblerOptions {
    /// Repair a tool call's arguments cut short into the object they began.
    pub repair_partial_arguments: bool,
    /// Keep the opaque `reasoning_details` the stream carries.
    pub keep_reasoning_details: bool,
    /// The markups in which text may hold a tool call.
    pub text_tool_calls: Vec<TextGrammar>,
    /// Close finished calls early once more than this many calls have begun
    /// (the request's `close_finished_tool_calls_after`); `None` never closes
    /// a call before the stream ends.
    pub close_finished_calls_after: Option<i64>,
}

impl Default for AssemblerOptions {
    fn default() -> Self {
        Self {
            repair_partial_arguments: true,
            keep_reasoning_details: false,
            text_tool_calls: Vec::new(),
            close_finished_calls_after: None,
        }
    }
}

/// `StreamAssembler`: folds chat-completions chunks into deltas, one chunk
/// at a time.
#[non_exhaustive]
pub struct StreamAssembler {
    repair_partial_arguments: bool,
    keep_reasoning_details: bool,
    close_finished_calls_after: Option<i64>,
    /// The usage object, once a chunk carried one.
    pub usage: Option<Map<String, Value>>,
    /// The finish reason, once a chunk carried one.
    pub finish_reason: Option<String>,
    /// The `reasoning_details` entries seen so far.
    pub reasoning_details: Vec<Map<String, Value>>,
    calls: BTreeMap<usize, OpenCall>,
    slot_by_index: HashMap<i64, usize>,
    stream_tag: String,
    guard: Option<TextToolCallGuard<DsmlGrammar>>,
    generated: String,
}

fn delta_of(kind: ProviderDeltaKind) -> ProviderDelta {
    ProviderDelta::new(kind)
}

impl StreamAssembler {
    /// A fresh assembler.
    pub fn new(options: AssemblerOptions) -> Self {
        let guard = (!options.text_tool_calls.is_empty())
            .then(|| dsml_guard(i64::try_from(DEFAULT_HOLD_LIMIT).unwrap_or(i64::MAX)).ok())
            .flatten();
        Self {
            repair_partial_arguments: options.repair_partial_arguments,
            keep_reasoning_details: options.keep_reasoning_details,
            close_finished_calls_after: options.close_finished_calls_after,
            usage: None,
            finish_reason: None,
            reasoning_details: Vec::new(),
            calls: BTreeMap::new(),
            slot_by_index: HashMap::new(),
            stream_tag: Uuid::new_v4().simple().to_string()[..12].to_owned(),
            guard,
            generated: String::new(),
        }
    }

    /// The random tag the generated call ids carry (`call_<tag>_<slot>`).
    pub fn stream_tag(&self) -> &str {
        &self.stream_tag
    }

    /// `feed`: the deltas one parsed chunk produces; a `progress` delta when
    /// it said nothing.
    pub fn feed(&mut self, chunk: &Map<String, Value>) -> Vec<ProviderDelta> {
        let mut out = Vec::new();
        let usage = chunk.get("usage");
        if let Some(Value::Object(map)) = usage
            && !map.is_empty()
        {
            self.usage = Some(map.clone());
        }
        let mut spoke = usage.is_some_and(truthy);
        let choices: &[Value] = match chunk.get("choices") {
            Some(Value::Array(items)) => items,
            _ => &[],
        };
        let empty = Map::new();
        for choice in choices {
            let Value::Object(choice) = choice else {
                continue;
            };
            let delta = match choice.get("delta") {
                Some(Value::Object(delta)) => delta,
                _ => &empty,
            };
            // `reasoning_content` (DeepSeek, vLLM) and `reasoning`
            // (OpenRouter, newer vLLM) carry the same thing.
            let reasoning = first_truthy(&[delta.get("reasoning_content"), delta.get("reasoning")]);
            let content = delta.get("content");
            let calls: &[Value] = match delta.get("tool_calls") {
                Some(Value::Array(calls)) => calls,
                _ => &[],
            };
            if let Some(Value::String(text)) = reasoning
                && !text.is_empty()
            {
                self.generated.push_str(text);
                // The same chunk may also begin the answer or end the message;
                // its thinking half says so, since the loop reads one delta at
                // a time.
                let answer_follows = matches!(content, Some(Value::String(text)) if !text.is_empty())
                    || calls.iter().any(Value::is_object)
                    || choice.get("finish_reason").is_some_and(truthy);
                let mut item = delta_of(ProviderDeltaKind::Thinking);
                item.content = Some(text.clone());
                item.answer_follows = answer_follows;
                out.push(item);
                spoke = true;
            }
            if let Some(Value::Array(details)) = delta.get("reasoning_details")
                && !details.is_empty()
            {
                spoke = true;
                if self.keep_reasoning_details {
                    // Whole entries, one per finished reasoning item.
                    self.reasoning_details
                        .extend(details.iter().filter_map(|item| item.as_object().cloned()));
                }
            }
            if let Some(Value::String(content)) = content
                && !content.is_empty()
            {
                self.generated.push_str(content);
                let shown = match self.guard.as_mut() {
                    // A grammar that cannot read its held text lets it through.
                    Some(guard) => guard.feed(content).unwrap_or_else(|_| content.clone()),
                    None => content.clone(),
                };
                if shown.is_empty() {
                    // Held text still proves the server is alive.
                    out.push(delta_of(ProviderDeltaKind::Progress));
                } else {
                    let mut item = delta_of(ProviderDeltaKind::Text);
                    item.content = Some(shown);
                    out.push(item);
                }
                spoke = true;
            }
            for call in calls {
                if let Value::Object(fragment) = call {
                    out.extend(self.tool_call_fragment(fragment));
                    spoke = true;
                }
            }
            if let Some(reason) = choice.get("finish_reason").filter(|reason| truthy(reason)) {
                self.finish_reason = Some(crate::util::py_str(reason));
                spoke = true;
            }
        }
        if !spoke {
            out.push(delta_of(ProviderDeltaKind::Progress));
        }
        out
    }

    /// `_tool_call_fragment`: assemble one fragment into the call it belongs
    /// to. Calls are keyed by `index`; a fragment whose `index` is taken by a
    /// call with a different server id starts a new call.
    fn tool_call_fragment(&mut self, fragment: &Map<String, Value>) -> Vec<ProviderDelta> {
        let mut out = Vec::new();
        let index = match fragment.get("index") {
            Some(value @ Value::Number(_)) => as_int(value),
            _ => None,
        }
        .unwrap_or_else(|| i64::try_from(self.slot_by_index.len()).unwrap_or(i64::MAX));
        let server_id = match fragment.get("id") {
            Some(Value::String(id)) => Some(id.as_str()),
            _ => None,
        };
        let mut slot = self.slot_by_index.get(&index).copied();
        if let (Some(existing), Some(id)) = (slot, server_id.filter(|id| !id.is_empty()))
            && let Some(call) = self.calls.get(&existing)
            && call.call_id != id
            && call.started
        {
            slot = None;
        }
        let slot = match slot {
            Some(slot) => slot,
            None => {
                if self.close_finished_calls_after.is_some_and(|after| {
                    i64::try_from(self.calls.len()).unwrap_or(i64::MAX) >= after
                }) {
                    // The call beginning now is past that many: what is
                    // finished before it is closed now.
                    out.extend(self.close_finished_calls());
                }
                let fresh = self.calls.len();
                self.slot_by_index.insert(index, fresh);
                self.calls.insert(
                    fresh,
                    OpenCall {
                        call_id: server_id.filter(|id| !id.is_empty()).map_or_else(
                            || format!("call_{}_{fresh}", self.stream_tag),
                            str::to_owned,
                        ),
                        name: String::new(),
                        arguments: String::new(),
                        started: false,
                        closed: false,
                    },
                );
                fresh
            }
        };
        let function = match fragment.get("function") {
            Some(Value::Object(function)) => Some(function),
            _ => None,
        };
        let Some(call) = self.calls.get_mut(&slot) else {
            return out;
        };
        if call.closed {
            // Its arguments were already a whole object, so nothing appended
            // to them could still parse: dropped, the call stays as it closed.
            if function
                .and_then(|f| f.get("arguments"))
                .is_some_and(truthy)
            {
                tracing::debug!(
                    target: "protocore.providers.openai_compat.stream",
                    "dropped arguments that arrived after call {} was complete",
                    call.call_id
                );
            }
            return out;
        }
        if let Some(id) = server_id.filter(|id| !id.is_empty())
            && !call.started
        {
            call.call_id = id.to_owned();
        }
        if let Some(Value::String(name)) = function.and_then(|f| f.get("name"))
            && !name.is_empty()
            && call.name.is_empty()
        {
            call.name = name.clone();
        }
        if !call.started && !call.name.is_empty() {
            call.started = true;
            let mut start = delta_of(ProviderDeltaKind::ToolUseStart);
            start.tool_call_id = Some(call.call_id.clone());
            start.tool_name = Some(call.name.clone());
            out.push(start);
            if !call.arguments.is_empty() {
                // Arguments that arrived before the name are released with it.
                let mut early = delta_of(ProviderDeltaKind::ToolUseInput);
                early.tool_call_id = Some(call.call_id.clone());
                early.tool_input_delta = Some(call.arguments.clone());
                out.push(early);
            }
        }
        if let Some(Value::String(name)) = function.and_then(|f| f.get("name")) {
            self.generated.push_str(name);
        }
        if let Some(Value::String(piece)) = function.and_then(|f| f.get("arguments"))
            && !piece.is_empty()
        {
            self.generated.push_str(piece);
            call.arguments.push_str(piece);
            if call.started {
                let mut item = delta_of(ProviderDeltaKind::ToolUseInput);
                item.tool_call_id = Some(call.call_id.clone());
                item.tool_input_delta = Some(piece.clone());
                out.push(item);
            }
        }
        out
    }

    /// `_close_finished_calls`: a `tool_use_stop` for the open calls, oldest
    /// first, whose arguments are a whole object.
    ///
    /// Asked when a new call begins. The walk stops at the first open call
    /// that is not whole yet: one with no name, no arguments, or arguments
    /// that do not parse as a bare JSON object (a server may still send the
    /// rest, and a fenced or wrapped object is read only by
    /// [`close`](Self::close)). That call and every call after it close with
    /// the stream, as before, so the stops always leave in the order the
    /// calls began: the loop runs a message's calls in the order of their
    /// stops.
    fn close_finished_calls(&mut self) -> Vec<ProviderDelta> {
        let mut out = Vec::new();
        for call in self.calls.values_mut() {
            if call.closed {
                continue;
            }
            if !call.started || py_strip(&call.arguments).is_empty() {
                break;
            }
            let Some(Value::Object(value)) = json_loads(&call.arguments) else {
                break;
            };
            call.closed = true;
            let mut stop = delta_of(ProviderDeltaKind::ToolUseStop);
            stop.tool_call_id = Some(call.call_id.clone());
            stop.tool_name = Some(call.name.clone());
            stop.tool_input_final = Some(value);
            stop.is_block_end = true;
            out.push(stop);
        }
        out
    }

    /// Whether the stream has begun any tool call, closed early or not.
    pub fn has_open_calls(&self) -> bool {
        !self.calls.is_empty()
    }

    /// `generated_text`: everything the model wrote so far - reasoning, text,
    /// call names and arguments - which an output estimate is made from when
    /// the stream ends before the server reported its usage.
    pub fn generated_text(&self) -> &str {
        &self.generated
    }

    /// `resolved_finish`: the server's finish reason, or the one its calls
    /// imply.
    pub fn resolved_finish(&self) -> String {
        match self
            .finish_reason
            .as_deref()
            .filter(|reason| !reason.is_empty())
        {
            Some(reason) => reason.to_owned(),
            None if !self.calls.is_empty() => "tool_calls".to_owned(),
            None => "stop".to_owned(),
        }
    }

    /// `close`: a `tool_use_stop` for every call still open, in the order the
    /// calls began, flagged when its arguments were cut short.
    pub fn close(&mut self) -> Vec<ProviderDelta> {
        let mut out = self.release_held_text();
        let cut_by_cap = self.resolved_finish() == "length";
        let slots: Vec<usize> = self.calls.keys().copied().collect();
        for slot in slots {
            let Some(call) = self.calls.get(&slot) else {
                continue;
            };
            if call.closed {
                continue;
            }
            let name = if call.name.is_empty() {
                "unknown".to_owned()
            } else {
                call.name.clone()
            };
            if !call.started {
                let mut start = delta_of(ProviderDeltaKind::ToolUseStart);
                start.tool_call_id = Some(call.call_id.clone());
                start.tool_name = Some(name.clone());
                out.push(start);
            }
            let (arguments, partial) = self.parse_arguments(&call.arguments);
            let mut stop = delta_of(ProviderDeltaKind::ToolUseStop);
            stop.tool_call_id = Some(call.call_id.clone());
            stop.tool_name = Some(name);
            stop.tool_input_final = Some(arguments);
            stop.is_block_end = true;
            stop.truncated_by_output_cap = partial && cut_by_cap;
            stop.args_partial_truncated = partial;
            out.push(stop);
        }
        if self.finish_reason.is_none() && !self.calls.is_empty() {
            // Some servers end a stream of calls with `[DONE]` and no finish
            // reason.
            self.finish_reason = Some("tool_calls".to_owned());
        }
        self.calls.clear();
        self.slot_by_index.clear();
        out
    }

    /// `_release_held_text`: the text the guard held, and the calls it
    /// encoded opened as ordinary calls.
    fn release_held_text(&mut self) -> Vec<ProviderDelta> {
        let Some(guard) = self.guard.as_mut() else {
            return Vec::new();
        };
        let Ok(held) = guard.finish() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if !held.prose.is_empty() {
            let mut text = delta_of(ProviderDeltaKind::Text);
            text.content = Some(held.prose);
            out.push(text);
        }
        let recovered = held.calls.len();
        for (number, call) in held.calls.iter().enumerate() {
            let slot = self.calls.len();
            self.calls.insert(
                slot,
                OpenCall {
                    call_id: format!("call_{}_text{number}", self.stream_tag),
                    name: call.name.clone(),
                    arguments: call.arguments_json(),
                    started: false,
                    closed: false,
                },
            );
        }
        if recovered > 0 && matches!(self.finish_reason.as_deref(), None | Some("stop")) {
            self.finish_reason = Some("tool_calls".to_owned());
        }
        out
    }

    /// `_parse_arguments`: the call's arguments as an object, and whether
    /// they were cut short.
    fn parse_arguments(&self, raw: &str) -> (Map<String, Value>, bool) {
        if py_strip(raw).is_empty() {
            return (Map::new(), false);
        }
        if let Some(value) = json_loads(raw) {
            return match value {
                Value::Object(map) => (map, false),
                other => {
                    let mut wrapped = Map::new();
                    wrapped.insert("value".into(), other);
                    (wrapped, false)
                }
            };
        }
        let text = PyStr::from(raw);
        let (parsed, repaired) = match PartialJSONParser::default().parse_with_flag(&text) {
            Ok(pair) => pair,
            // `OutputParserException`: nothing read. (An error of another
            // class, such as an integer past the digit limit, reads the same.)
            Err(_) => (None, true),
        };
        let repaired = repaired || parsed.is_none();
        if repaired && !self.repair_partial_arguments {
            return (Map::new(), true);
        }
        let arguments = match parsed.map(|value| value.to_serde_lossy()) {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        (arguments, repaired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chunk(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn lines_follow_splitlines_across_chunks() {
        let mut body = BodyLines::default();
        let mut lines = body.push(b"data: a\r");
        lines.extend(body.push(b"\ndata: b\n\n:x"));
        lines.extend(body.finish());
        assert_eq!(lines, ["data: a", "data: b", "", ":x"]);
    }

    #[test]
    fn the_unfinished_line_and_event_are_measured() {
        let mut body = BodyLines::default();
        assert!(body.push(b"data: ab").is_empty());
        assert!(body.push(b"cd").is_empty());
        assert_eq!(body.buffered_len(), 10);
        assert_eq!(body.push(b"\n"), ["data: abcd"]);
        assert_eq!(body.buffered_len(), 0);
        // A cut character waits in the decoder and is counted there.
        assert!(body.push(&"é".as_bytes()[..1]).is_empty());
        assert_eq!(body.buffered_len(), 1);
        let mut sse = SseDecoder::default();
        assert_eq!(sse.push_line("data: abc"), None);
        assert_eq!(sse.push_line("data:de"), None);
        assert_eq!(sse.push_line("event: x"), None);
        assert_eq!(sse.buffered_len(), "abc\nde".len());
        assert_eq!(sse.push_line(""), Some(SseItem::Data("abc\nde".into())));
        assert_eq!(sse.buffered_len(), 0);
    }

    #[test]
    fn utf8_split_inside_a_character() {
        let mut body = BodyLines::default();
        let bytes = "é\n".as_bytes();
        let mut lines = body.push(&bytes[..1]);
        lines.extend(body.push(&bytes[1..]));
        assert_eq!(lines, ["é"]);
    }

    #[test]
    fn sse_joins_data_and_reports_comments() {
        let mut sse = SseDecoder::default();
        let mut out = Vec::new();
        for line in [
            "data: {\"a\":",
            "data:1}",
            "",
            ": ping",
            "event: x",
            "data:tail",
        ] {
            out.extend(sse.push_line(line));
        }
        out.extend(sse.finish());
        assert_eq!(
            out,
            [
                SseItem::Data("{\"a\":\n1}".into()),
                SseItem::Comment,
                SseItem::Data("tail".into())
            ]
        );
    }

    #[test]
    fn tool_calls_by_fragments() {
        let mut assembler = StreamAssembler::new(AssemblerOptions::default());
        let mut out = Vec::new();
        for value in [
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"f","arguments":"{\"a\""}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":1}"}}]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ] {
            out.extend(assembler.feed(&chunk(value)));
        }
        out.extend(assembler.close());
        let kinds: Vec<_> = out.iter().map(|d| d.kind).collect();
        assert_eq!(
            kinds,
            [
                ProviderDeltaKind::ToolUseStart,
                ProviderDeltaKind::ToolUseInput,
                ProviderDeltaKind::ToolUseInput,
                ProviderDeltaKind::ToolUseStop,
            ]
        );
        let stop = out.last().unwrap();
        assert_eq!(stop.tool_input_final, chunk(json!({"a": 1})).into());
        assert!(!stop.args_partial_truncated);
    }

    #[test]
    fn cut_arguments_are_repaired_and_flagged() {
        let mut assembler = StreamAssembler::new(AssemblerOptions::default());
        assembler.feed(&chunk(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"f","arguments":"{\"a\": 1, \"b\": [1,"}}]},"finish_reason":"length"}]})));
        let out = assembler.close();
        let stop = out.last().unwrap();
        assert!(stop.args_partial_truncated && stop.truncated_by_output_cap);
        assert_eq!(
            stop.tool_input_final.as_ref().unwrap().get("a"),
            Some(&json!(1))
        );
    }

    #[test]
    fn usage_shapes_normalize() {
        let usage = chunk(json!({"prompt_tokens": 10, "completion_tokens": 5,
            "prompt_tokens_details": {"cached_tokens": 4},
            "completion_tokens_details": {"reasoning_tokens": 2}, "cost": 0.5}));
        let normalized = normalize_usage(&usage).unwrap();
        assert_eq!(normalized["input_tokens"], 10);
        assert_eq!(normalized["cache_read_tokens"], 4);
        assert_eq!(normalized["reasoning_tokens"], 2);
        assert_eq!(normalized["total_tokens"], 15);
        assert_eq!(normalized["cost_usd"], 0.5);
    }

    #[test]
    fn usage_of_an_anthropic_shaped_count_is_summed_up_to_the_whole_prompt() {
        // No `prompt_tokens`: the cache is outside `input_tokens` and added.
        let anthropic = chunk(json!({"input_tokens": 30, "output_tokens": 5,
            "cache_read_input_tokens": 900, "cache_creation_input_tokens": 70}));
        let normalized = normalize_usage(&anthropic).unwrap();
        assert_eq!(normalized["input_tokens"], 1000);
        assert_eq!(normalized["cache_read_tokens"], 900);
        assert_eq!(normalized["cache_creation_input_tokens"], 70);
        assert_eq!(normalized["total_tokens"], 1005);
        // An OpenAI-shaped count already is the whole prompt.
        let openai = chunk(json!({"prompt_tokens": 1000, "completion_tokens": 5,
            "cache_read_input_tokens": 900}));
        assert_eq!(normalize_usage(&openai).unwrap()["input_tokens"], 1000);
    }

    #[test]
    fn usage_counts_at_the_edges_are_read_or_refused_never_overflow() {
        let limit = USAGE_COUNT_LIMIT;
        // Every field the normalisation reads, at each edge, alone and beside
        // a neighbour at the limit: the sums after it never overflow.
        let values: Vec<(Value, Option<i64>)> = vec![
            (json!(-1), Some(0)),
            (json!(0), Some(0)),
            (json!(limit), Some(limit)),
            (json!(limit + 1), None),
            (json!(i64::MAX), None),
            (json!(u64::MAX), None),
            (json!(1e300), None),
            (json!(-1e300), Some(0)),
            (json!(1.5), Some(1)),
            (json!("12"), Some(12)),
            (json!("9".repeat(40)), None),
            (json!("9".repeat(5000)), Some(0)),
            (json!("-99999999999999999999999"), Some(0)),
            (json!(true), Some(0)),
            (json!("x"), Some(0)),
        ];
        type Shape = (&'static str, fn(Value) -> Value);
        let shapes: [Shape; 8] = [
            (
                "input_tokens",
                |v| json!({"prompt_tokens": v, "completion_tokens": USAGE_COUNT_LIMIT}),
            ),
            (
                "output_tokens",
                |v| json!({"prompt_tokens": USAGE_COUNT_LIMIT, "completion_tokens": v}),
            ),
            (
                "total_tokens",
                |v| json!({"prompt_tokens": 1, "total_tokens": v}),
            ),
            (
                "cache_read_tokens",
                |v| json!({"prompt_tokens_details": {"cached_tokens": v}}),
            ),
            (
                "cache_read_tokens",
                |v| json!({"prompt_cache_hit_tokens": v}),
            ),
            (
                "reasoning_tokens",
                |v| json!({"completion_tokens_details": {"reasoning_tokens": v}}),
            ),
            (
                "cache_creation_input_tokens",
                |v| json!({"cache_creation_input_tokens": v}),
            ),
            (
                "input_tokens",
                |v| json!({"input_tokens": v, "output_tokens": v}),
            ),
        ];
        for (key, shape) in shapes {
            for (value, expected) in &values {
                let usage = chunk(shape(value.clone()));
                let got = normalize_usage(&usage);
                match expected {
                    Some(n) => {
                        let normalized = got.unwrap_or_else(|e| panic!("{key} {value}: {e}"));
                        if key == "total_tokens" {
                            let total = if *n == 0 { 1 } else { *n };
                            assert_eq!(normalized[key], total, "{value}");
                        } else {
                            assert_eq!(normalized[key], *n, "{key} {value}");
                        }
                    }
                    None => {
                        let error = got.expect_err(&format!("{key} {value}"));
                        assert!(
                            error.to_string().contains("past 9007199254740991"),
                            "{error}"
                        );
                    }
                }
            }
        }
        // Both at the limit: the stated total is their exact sum.
        let both = normalize_usage(&chunk(
            json!({"prompt_tokens": limit, "completion_tokens": limit}),
        ))
        .unwrap();
        assert_eq!(both["total_tokens"], 2 * limit);
    }

    #[test]
    fn finish_mapping() {
        assert_eq!(map_finish(Some("function_call")), FinishReason::ToolUse);
        assert_eq!(map_finish(Some("weird")), FinishReason::Stop);
        assert_eq!(map_finish(None), FinishReason::Stop);
    }

    fn fragment(
        index: i64,
        id: Option<&str>,
        name: Option<&str>,
        arguments: &str,
    ) -> Map<String, Value> {
        let mut function = json!({"arguments": arguments});
        if let Some(name) = name {
            function["name"] = json!(name);
        }
        let mut call = json!({"index": index, "function": function});
        if let Some(id) = id {
            call["id"] = json!(id);
        }
        chunk(json!({"choices": [{"delta": {"tool_calls": [call]}}]}))
    }

    fn closing(after: Option<i64>) -> StreamAssembler {
        StreamAssembler::new(AssemblerOptions {
            close_finished_calls_after: after,
            ..AssemblerOptions::default()
        })
    }

    fn shape(deltas: &[ProviderDelta]) -> Vec<(ProviderDeltaKind, Option<String>)> {
        deltas
            .iter()
            .map(|d| (d.kind, d.tool_call_id.clone()))
            .collect()
    }

    fn stops(deltas: &[ProviderDelta]) -> Vec<Option<String>> {
        deltas
            .iter()
            .filter(|d| d.kind == ProviderDeltaKind::ToolUseStop)
            .map(|d| d.tool_call_id.clone())
            .collect()
    }

    fn ids(list: &[&str]) -> Vec<Option<String>> {
        list.iter().map(|id| Some((*id).to_owned())).collect()
    }

    #[test]
    fn within_the_count_every_stop_comes_with_the_end() {
        for after in [None, Some(3)] {
            let mut assembler = closing(after);
            let mut deltas = Vec::new();
            for (index, id) in ["a", "b", "c"].into_iter().enumerate() {
                deltas.extend(assembler.feed(&fragment(index as i64, Some(id), Some("A"), "{}")));
            }
            assert!(stops(&deltas).is_empty());
            assert_eq!(stops(&assembler.close()), ids(&["a", "b", "c"]));
        }
    }

    #[test]
    fn finished_calls_close_once_more_than_the_count_have_begun() {
        use ProviderDeltaKind as K;
        let mut assembler = closing(Some(2));
        let mut deltas = assembler.feed(&fragment(0, Some("a"), Some("A"), "{}"));
        deltas.extend(assembler.feed(&fragment(1, Some("b"), Some("B"), "{}")));
        assert!(stops(&deltas).is_empty());
        let third = assembler.feed(&fragment(2, Some("c"), Some("C"), "{}"));
        assert_eq!(
            shape(&third),
            [
                (K::ToolUseStop, Some("a".into())),
                (K::ToolUseStop, Some("b".into())),
                (K::ToolUseStart, Some("c".into())),
                (K::ToolUseInput, Some("c".into())),
            ]
        );
        let fourth = assembler.feed(&fragment(3, Some("d"), Some("D"), "{}"));
        assert_eq!(shape(&fourth)[0], (K::ToolUseStop, Some("c".into())));
    }

    #[test]
    fn a_call_is_closed_as_soon_as_the_next_one_begins() {
        use ProviderDeltaKind as K;
        let mut assembler = closing(Some(0));
        let mut first = assembler.feed(&fragment(0, Some("a"), Some("Read"), "{\"path\": "));
        first.extend(assembler.feed(&fragment(0, None, None, "\"x.py\"}")));
        assert_eq!(
            first.iter().map(|d| d.kind).collect::<Vec<_>>(),
            [K::ToolUseStart, K::ToolUseInput, K::ToolUseInput]
        );
        let second = assembler.feed(&fragment(1, Some("b"), Some("List"), "{}"));
        assert_eq!(
            shape(&second),
            [
                (K::ToolUseStop, Some("a".into())),
                (K::ToolUseStart, Some("b".into())),
                (K::ToolUseInput, Some("b".into())),
            ]
        );
        assert_eq!(
            second[0]
                .tool_input_final
                .as_ref()
                .map(|m| Value::Object(m.clone())),
            Some(json!({"path": "x.py"}))
        );
        assert!(!second[0].args_partial_truncated);
        assert!(assembler.has_open_calls());
        let rest = assembler.close();
        assert_eq!(shape(&rest), [(K::ToolUseStop, Some("b".into()))]);
        assert_eq!(assembler.resolved_finish(), "tool_calls");
    }

    #[test]
    fn a_call_whose_arguments_are_not_whole_yet_stays_open_until_the_end() {
        use ProviderDeltaKind as K;
        let mut assembler = closing(Some(0));
        assembler.feed(&fragment(0, Some("a"), Some("Read"), "{\"path\": \"x"));
        let kinds: Vec<_> = assembler
            .feed(&fragment(1, Some("b"), Some("List"), "{}"))
            .iter()
            .map(|d| d.kind)
            .collect();
        assert_eq!(kinds, [K::ToolUseStart, K::ToolUseInput]);
        assembler.feed(&fragment(0, None, None, ".py\"}"));
        let closed = assembler.close();
        let got: Vec<_> = closed
            .iter()
            .map(|d| {
                (
                    d.tool_call_id.clone(),
                    d.tool_input_final.clone().map(Value::Object),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (Some("a".into()), Some(json!({"path": "x.py"}))),
                (Some("b".into()), Some(json!({}))),
            ]
        );
    }

    #[test]
    fn a_value_that_is_not_an_object_and_a_call_with_no_arguments_wait_for_the_end() {
        use ProviderDeltaKind as K;
        let mut assembler = closing(Some(0));
        assembler.feed(&fragment(0, Some("a"), Some("A"), "[1]"));
        assembler.feed(&fragment(1, Some("b"), Some("B"), ""));
        let kinds: Vec<_> = assembler
            .feed(&fragment(2, Some("c"), Some("C"), "{}"))
            .iter()
            .map(|d| d.kind)
            .collect();
        assert_eq!(kinds, [K::ToolUseStart, K::ToolUseInput]);
        assert_eq!(stops(&assembler.close()), ids(&["a", "b", "c"]));
    }

    #[test]
    fn no_call_closes_before_an_earlier_one_that_is_not_whole() {
        for (first, parsed) in [
            ("", json!({})),
            ("```json\n{\"v\": 0}\n```", json!({"v": 0})),
            ("Arguments: {\"v\": 0}", json!({"v": 0})),
        ] {
            let mut assembler = closing(Some(0));
            let mut deltas = assembler.feed(&fragment(0, Some("a"), Some("A"), first));
            for (index, id) in ["b", "c", "d"].into_iter().enumerate() {
                deltas.extend(assembler.feed(&fragment(
                    index as i64 + 1,
                    Some(id),
                    Some("B"),
                    "{}",
                )));
            }
            assert!(stops(&deltas).is_empty(), "{first}");
            let closed = assembler.close();
            assert_eq!(stops(&closed), ids(&["a", "b", "c", "d"]));
            let stop = closed
                .iter()
                .find(|d| d.kind == ProviderDeltaKind::ToolUseStop)
                .expect("a stop");
            assert_eq!(
                stop.tool_input_final.clone().map(Value::Object),
                Some(parsed)
            );
            assert!(!stop.args_partial_truncated);
        }
    }

    #[test]
    fn calls_close_in_order_once_the_earlier_one_is_whole() {
        use ProviderDeltaKind as K;
        let mut assembler = closing(Some(0));
        let mut deltas = assembler.feed(&fragment(0, Some("a"), Some("A"), "{\"v\": "));
        deltas.extend(assembler.feed(&fragment(1, Some("b"), Some("B"), "{}")));
        assert!(stops(&deltas).is_empty());
        assembler.feed(&fragment(0, None, None, "0}"));
        let third = assembler.feed(&fragment(2, Some("c"), Some("C"), "{}"));
        assert_eq!(
            shape(&third),
            [
                (K::ToolUseStop, Some("a".into())),
                (K::ToolUseStop, Some("b".into())),
                (K::ToolUseStart, Some("c".into())),
                (K::ToolUseInput, Some("c".into())),
            ]
        );
        assert_eq!(
            third[0].tool_input_final.clone().map(Value::Object),
            Some(json!({"v": 0}))
        );
        assert_eq!(stops(&assembler.close()), ids(&["c"]));
    }

    #[test]
    fn a_call_with_no_name_yet_blocks_the_later_ones() {
        use ProviderDeltaKind as K;
        let mut assembler = closing(Some(0));
        assembler.feed(&chunk(
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{}"}}]}}]}),
        ));
        let mut deltas = assembler.feed(&fragment(1, Some("b"), Some("B"), "{}"));
        deltas.extend(assembler.feed(&fragment(2, Some("c"), Some("C"), "{}")));
        assert!(stops(&deltas).is_empty());
        let closing = assembler.close();
        assert_eq!(stops(&closing)[1..], ids(&["b", "c"])[..]);
        assert_eq!(closing[0].kind, K::ToolUseStart);
    }

    #[test]
    fn arguments_for_a_call_already_closed_are_dropped() {
        let mut assembler = closing(Some(0));
        assembler.feed(&fragment(
            0,
            Some("a"),
            Some("Read"),
            "{\"path\": \"x.py\"}",
        ));
        assembler.feed(&fragment(1, Some("b"), Some("List"), "{}"));
        assert!(assembler.feed(&fragment(0, None, None, "}")).is_empty());
        assert!(assembler.feed(&fragment(0, None, None, "")).is_empty());
        assert_eq!(stops(&assembler.close()), ids(&["b"]));
    }

    #[test]
    fn what_the_model_wrote_is_kept_for_an_estimate() {
        let mut assembler = StreamAssembler::new(AssemblerOptions::default());
        assembler.feed(&chunk(
            json!({"choices": [{"delta": {"reasoning_content": "think ", "content": "say "}}]}),
        ));
        assembler.feed(&fragment(0, Some("a"), Some("Read"), "{\"p\": 1}"));
        assert_eq!(assembler.generated_text(), "think say Read{\"p\": 1}");
    }

    #[test]
    fn a_chunk_that_ends_the_reasoning_and_begins_the_answer_says_so() {
        let cases = [
            (json!({"reasoning_content": "done."}), false),
            (json!({"reasoning_content": "done.", "content": ""}), false),
            (
                json!({"reasoning_content": "done.", "content": null}),
                false,
            ),
            (
                json!({"reasoning_content": "done.", "content": "The answer"}),
                true,
            ),
            (json!({"reasoning": "done.", "content": "\n"}), true),
            (
                json!({"reasoning_content": "done.", "tool_calls": [{"index": 0}]}),
                true,
            ),
            (
                json!({"reasoning_content": "done.", "tool_calls": [{"index": 0, "function": {"arguments": ""}}]}),
                true,
            ),
            (
                json!({"reasoning_content": "ok.", "tool_calls": [{"index": 0, "id": "a",
                    "function": {"name": "Read", "arguments": "{}"}}]}),
                true,
            ),
        ];
        for (delta, follows) in cases {
            let deltas = StreamAssembler::new(AssemblerOptions::default())
                .feed(&chunk(json!({"choices": [{"delta": delta}]})));
            assert_eq!(deltas[0].kind, ProviderDeltaKind::Thinking, "{delta}");
            assert_eq!(deltas[0].answer_follows, follows, "{delta}");
            assert!(deltas[1..].iter().all(|d| !d.answer_follows), "{delta}");
            if follows && deltas.len() > 1 {
                assert!(matches!(
                    deltas[1].kind,
                    ProviderDeltaKind::Text | ProviderDeltaKind::ToolUseStart
                ));
            }
        }
    }

    #[test]
    fn a_reasoning_chunk_that_carries_the_finish_reason_says_so() {
        for finish in ["stop", "length", "tool_calls"] {
            let mut assembler = StreamAssembler::new(AssemblerOptions::default());
            let deltas = assembler.feed(&chunk(
                json!({"choices": [{"delta": {"reasoning_content": " end."}, "finish_reason": finish}]}),
            ));
            assert_eq!(deltas[0].kind, ProviderDeltaKind::Thinking);
            assert!(deltas[0].answer_follows);
            assert_eq!(assembler.finish_reason.as_deref(), Some(finish));
            // A finish on a chunk without reasoning has no thinking half to mark.
            let bare = assembler.feed(&chunk(
                json!({"choices": [{"delta": {}, "finish_reason": finish}]}),
            ));
            assert!(bare.iter().all(|d| d.kind != ProviderDeltaKind::Thinking));
        }
    }

    #[test]
    fn a_reasoning_chunk_with_a_call_that_has_no_name_yet_says_so() {
        let deltas =
            StreamAssembler::new(AssemblerOptions::default()).feed(&chunk(json!({"choices": [
                {"delta": {"reasoning_content": "ok.", "tool_calls": [{"index": 0, "id": "a"}]}}
            ]})));
        assert_eq!(
            deltas.iter().map(|d| d.kind).collect::<Vec<_>>(),
            [ProviderDeltaKind::Thinking]
        );
        assert!(deltas[0].answer_follows);
    }

    #[test]
    fn a_reasoning_chunk_whose_text_is_held_by_the_tool_call_guard_says_so() {
        // The text is held, so the delta after the thinking one is a progress
        // delta, not text; the answer is under way all the same.
        let deltas = StreamAssembler::new(AssemblerOptions {
            text_tool_calls: vec![TextGrammar::Dsml],
            ..AssemblerOptions::default()
        })
        .feed(&chunk(json!({"choices": [
            {"delta": {"reasoning_content": "ok.", "content": "<\u{ff5c}DSML\u{ff5c}tool_calls>"}}
        ]})));
        assert_eq!(
            deltas.iter().map(|d| d.kind).collect::<Vec<_>>(),
            [ProviderDeltaKind::Thinking, ProviderDeltaKind::Progress]
        );
        assert!(deltas[0].answer_follows);
        assert!(!deltas[1].answer_follows);
    }
}
