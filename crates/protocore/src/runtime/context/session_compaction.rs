// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/session_compaction.py @ 5e0f073.
//!
//! Compacting a session between runs: one summary in place of most of its
//! history. [`compact_session`] takes a history and returns what should
//! replace it; the caller commits it ([`SessionCompaction::apply`] for a
//! host's own store, the engine's `replace_history` for an engine).
//!
//! * `ladder` - `SummariserLadder` (`:951-1011`);
//! * `format` - `str.format_map` over `_Missing` (`:129`);
//! * `run` - `_guard`, `_Run`, `compact_session` (`:647-927`);
//! * this file - the constants, the settings and prompts, the hold, the
//!   result, and the pure functions (`:94-644`).

mod cancellable;
mod format;
mod ladder;
mod run;

use std::collections::HashSet;
use std::sync::Arc;

use regex::Regex;
use serde_json::Value;

pub use self::format::{FormatError, FormatValue, format_missing};
pub use self::ladder::{Fallback, LOGGER, Summariser, SummariserLadder, fixed_fallback};
pub use self::run::{
    CancelFlag, CompactArgs, DecorateFn, HostRun, ProgressFn, RenderFn, RunCounters, RunParts,
    SessionCompactionError, SleepFn, commit_session_compaction, compact_session, guard_call,
};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{
    ContentBlock, Message, MessageOrigin, MessageRole, OPERATOR_WORDS_METADATA_KEY,
};
use crate::runtime::context::compaction::estimate::estimate_message_tokens;
use crate::runtime::context::ledger::{is_ledger, operator_words};
use crate::runtime::skill_index::py_strip;

/// `Message.metadata` key on a session summary: `{reason, messages, kept,
/// summariser}` (`SESSION_COMPACTION_METADATA_KEY`, `:94`).
pub const SESSION_COMPACTION_METADATA_KEY: &str = "protocore.session_compaction";

/// The approximation the parts are sized by (`CHARS_PER_TOKEN`, `:100`).
pub const CHARS_PER_TOKEN: i64 = 4;

/// The origins of the loop's own scaffolding (`_SCAFFOLDING`, `:105`).
pub const SCAFFOLDING: [MessageOrigin; 3] = [
    MessageOrigin::Nudge,
    MessageOrigin::WindDown,
    MessageOrigin::Recovery,
];

/// `DEFAULT_SECTIONS` (`:109`).
pub const DEFAULT_SECTIONS: [&str; 5] = [
    "Instructions",
    "Facts",
    "Progress",
    "Open questions",
    "Identifiers",
];

/// `_DEFAULT_SECTION_RULES` (`:117`).
pub const DEFAULT_SECTION_RULES: &str = "Markdown with exactly these level-2 sections, each once, in this order: {headings}. Instructions: every rule, preference and boundary the user stated that still applies, in the user's words. Facts: what stays true — paths, hosts, commands that worked, decisions and their reasons. Progress: one entry per task or topic, with what was done, what is in progress and the exact next step. Open questions: what the transcript does not show; a missing result means the outcome is unknown, not that it happened. Identifiers: every path, id, URL, number or name later work may need, exactly as it appeared. Never write a secret value; name where it is kept instead.";

// ---- the texts ---------------------------------------------------------------------

/// The texts a session summary is asked with (`SummaryPrompts`, `:136`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SummaryPrompts {
    /// The section headings the summary is written under.
    pub sections: Vec<String>,
    /// The rules for those sections.
    pub section_rules: String,
    /// The request for a summary of the whole transcript at once.
    pub single: String,
    /// The request for a summary of one part of it.
    pub part: String,
    /// Notes for merging part summaries.
    pub merge_notes: String,
    /// The request to merge part summaries.
    pub merge: String,
    /// The rule every request carries.
    pub base_rule: String,
    /// The line that carries the caller's focus.
    pub focus: String,
    /// The request after a summary that broke the rules.
    pub retry: String,
}

impl Default for SummaryPrompts {
    fn default() -> Self {
        Self {
            sections: DEFAULT_SECTIONS.iter().map(|s| (*s).to_string()).collect(),
            section_rules: DEFAULT_SECTION_RULES.to_string(),
            single: "You keep the working memory of a long conversation between a user and an agent, so the agent can continue in a fresh context without the user explaining anything again. Write it in {language} as {sections}\n{base_rule}At most ~{max_words} words.".to_string(),
            part: "The text below is ONE PART (part {index} of {total}) of a longer conversation between a user and an agent. Write notes on this part only, in {language}, as {sections}\nAt most ~{max_words} words.".to_string(),
            merge_notes: "Below are notes on consecutive parts of one conversation, oldest first. Merge them into one set of notes in {language}, keeping the latest state of each task and every instruction, fact and identifier, as {sections}\nAt most ~{max_words} words.".to_string(),
            merge: "You keep the working memory of a long conversation between a user and an agent. Below are notes on consecutive parts of it, oldest first. Write the memory from them in {language} as {sections}\n{base_rule}At most ~{max_words} words.".to_string(),
            base_rule: "The text starts with <previous-summary>: the memory of this conversation as it stood before the transcript that follows. It is the base you update, not material to condense again: carry every instruction and fact in it forward unless the transcript withdraws it, keep every task in it until the transcript shows it finished, and add what is new.".to_string(),
            focus: "\n\nThe user asks to focus on: {instructions}".to_string(),
            retry: "\n\nYour previous attempt was rejected: {problem}. Write every section, each exactly once, in the given order.".to_string(),
        }
    }
}

impl SummaryPrompts {
    /// `rules()` (`:184`): the section rules with the headings in.
    pub fn rules(&self) -> Result<String, FormatError> {
        let headings = self
            .sections
            .iter()
            .map(|name| format!("## {name}"))
            .collect::<Vec<_>>()
            .join(" · ");
        format_missing(
            &self.section_rules,
            &[("headings", FormatValue::Str(&headings))],
        )
    }
}

/// The tunables of a session compaction (`SessionCompactionSettings`, `:189`).
#[derive(Clone, Debug, PartialEq)]
pub struct SessionCompactionSettings {
    /// The summary's floor in words; a large window raises it (`words_for`).
    pub max_words: i64,
    /// One word of summary per this many tokens of window: 4,000 words on a 400k window. The
    /// summary is the only memory of what it replaces; a fixed 1,200 words for a session of five
    /// parallel tasks kept only the latest one.
    pub words_per_window_tokens: i64,
    /// The most words a summary may have.
    pub words_cap: i64,
    /// Output tokens a summary word may take; some languages run at two and a half.
    pub tokens_per_word: i64,
    /// The fewest output tokens a summary call is given.
    pub min_output_tokens: i64,
    /// The most output tokens a summary call is given.
    pub max_output_tokens: i64,
    /// The size of one part. A transcript up to this is summarised in one call.
    pub chunk_tokens: i64,
    /// Parts in flight at once. Thirty at once is what a provider answers with a rate limit.
    pub parallel_calls: i64,
    /// At most this many rounds of merging part summaries.
    pub merge_rounds_max: i64,
    /// One summariser call's deadline; a stalled call gets one more try at twice this.
    pub call_timeout_seconds: f64,
    /// The pauses before a transiently failed call is asked again, one per retry.
    pub retry_pauses: Vec<f64>,
    /// The temperature of summary calls.
    pub temperature: f64,
    /// The user's passages a summary carries forward in its metadata for the next compaction and
    /// the in-run ledger to quote again.
    pub operator_passages_kept: i64,
    /// How much of an assistant message the transcript keeps, in characters.
    pub assistant_chars: i64,
    /// How much of a note it keeps.
    pub note_chars: i64,
    /// How much of a tool call's arguments it keeps.
    pub tool_argument_chars: i64,
    /// How much of a tool result it keeps.
    pub tool_result_chars: i64,
}

impl Default for SessionCompactionSettings {
    fn default() -> Self {
        Self {
            max_words: 1200,
            words_per_window_tokens: 100,
            words_cap: 8000,
            tokens_per_word: 3,
            min_output_tokens: 6000,
            max_output_tokens: 32_000,
            chunk_tokens: 30_000,
            parallel_calls: 6,
            merge_rounds_max: 4,
            call_timeout_seconds: 180.0,
            retry_pauses: vec![5.0, 20.0],
            temperature: 0.2,
            operator_passages_kept: 400,
            assistant_chars: 8000,
            note_chars: 12_000,
            tool_argument_chars: 1000,
            tool_result_chars: 1500,
        }
    }
}

impl SessionCompactionSettings {
    /// `words_for(window)` (`:222`): the summary's length budget for a model
    /// whose window is `window` tokens.
    pub fn words_for(&self, window: i64) -> i64 {
        if window <= 0 {
            return self.max_words;
        }
        self.max_words.max(
            self.words_cap
                .min(window.div_euclid(self.words_per_window_tokens.max(1))),
        )
    }

    /// `output_tokens_for(words)` (`:228`).
    pub fn output_tokens_for(&self, words: i64) -> i64 {
        self.max_output_tokens.min(
            self.min_output_tokens.max(
                words
                    .saturating_mul(self.tokens_per_word)
                    .saturating_add(1000),
            ),
        )
    }
}

/// What the summariser is given: the memory as it stood, and what happened
/// since, both whole (`SummaryInput`, `:246`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SummaryInput {
    /// The memory as it stood.
    pub previous: String,
    /// What happened since, as a transcript.
    pub transcript: String,
}

/// One step of a compaction, for a host that shows it (`CompactionProgress`,
/// `:254`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CompactionProgress {
    /// `summarising`, `merging` or `writing`.
    pub stage: String,
    /// How many parts the transcript was cut into.
    pub parts_total: i64,
    /// How many are summarised.
    pub parts_done: i64,
    /// The summariser at work.
    pub summariser: String,
}

impl CompactionProgress {
    /// A step `stage` of `parts_total` parts with `parts_done` done, by `summariser`.
    pub fn new(stage: &str, parts_total: i64, parts_done: i64, summariser: &str) -> Self {
        Self {
            stage: stage.to_string(),
            parts_total,
            parts_done,
            summariser: summariser.to_string(),
        }
    }
}

// ---- the result ----------------------------------------------------------------------

/// The outcome of [`compact_session`]: the summary and what it replaces
/// (`SessionCompaction`, `:285`).
///
/// `source` is the summarised prefix, held strongly: it is the revision the
/// summary was made against, compared by identity when the result is applied.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SessionCompaction {
    /// The summary message.
    pub summary: Arc<Message>,
    /// Its text.
    pub summary_text: String,
    /// The messages it summarises (the prefix it replaces).
    pub source: Vec<Arc<Message>>,
    /// Messages of the prefix carried past the summariser unchanged: the
    /// newest compaction ledger.
    pub carried: Vec<Arc<Message>>,
    /// The messages kept after it.
    pub tail: Vec<Arc<Message>>,
    /// The summariser that wrote it.
    pub summariser: String,
    /// Rungs of the ladder that failed before `summariser` answered.
    pub failures: Vec<String>,
    /// How many parts were summarised.
    pub parts: i64,
    /// How many merge rounds ran.
    pub merge_rounds: i64,
    /// Why the accepted summary failed the section check, or empty.
    pub section_problem: String,
    /// Why the compaction ran.
    pub reason: String,
}

impl SessionCompaction {
    /// `replaced` (`:310`).
    pub fn replaced(&self) -> usize {
        self.source.len()
    }

    /// `kept` (`:314`).
    pub fn kept(&self) -> usize {
        self.tail.len()
    }

    /// `history` (`:318`): the history as of the moment the summary was
    /// made, with the summary in place.
    pub fn history(&self) -> Vec<Arc<Message>> {
        let mut out = Vec::with_capacity(1 + self.carried.len() + self.tail.len());
        out.push(self.summary.clone());
        out.extend(self.carried.iter().cloned());
        out.extend(self.tail.iter().cloned());
        out
    }

    /// `applies_to(history)` (`:322`): whether `history` still starts with
    /// exactly the messages this summary replaces (by identity).
    pub fn applies_to(&self, history: &[Arc<Message>]) -> bool {
        if history.len() < self.source.len() {
            return false;
        }
        self.source
            .iter()
            .zip(history)
            .all(|(before, now)| Arc::ptr_eq(before, now))
    }

    /// `apply(history)` (`:328`): `history` with the summarised prefix
    /// replaced; everything after it is kept as it is now. `None` is the
    /// `ValueError` of a prefix that changed.
    pub fn apply(&self, history: &[Arc<Message>]) -> Option<Vec<Arc<Message>>> {
        if !self.applies_to(history) {
            return None;
        }
        let mut out = vec![self.summary.clone()];
        out.extend(self.carried.iter().cloned());
        out.extend(history[self.source.len()..].iter().cloned());
        Some(out)
    }
}

/// The message of the `ValueError` [`SessionCompaction::apply`] raises.
pub const STALE_COMPACTION: &str =
    "the summarised part of the history changed; this compaction is stale";

// ---- the hold --------------------------------------------------------------------------

/// A pause on automatic compaction, as a value a host persists
/// (`CompactionHold`, `:345`). `until` is wall-clock seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionHold {
    /// The prompt's tokens when the hold began.
    pub prompt_tokens: i64,
    /// How many compactions failed in a row.
    pub failures: i64,
    /// Until when compaction waits (wall-clock seconds); `None` until the prompt grows.
    pub until: Option<f64>,
    /// `failed` or `freed_little`.
    pub reason: String,
}

/// When automatic compaction waits, and for how long
/// (`CompactionHoldPolicy`, `:379`).
#[derive(Clone, Debug, PartialEq)]
pub struct CompactionHoldPolicy {
    /// The prompt must grow by this share of the window to end a hold.
    pub growth_ratio: f64,
    /// A failure holds this long, doubling with each failure in a row.
    pub retry_seconds: f64,
    /// The longest wait after failures, in seconds.
    pub retry_max_seconds: f64,
    /// A pass that took less than this share off the prompt freed nothing.
    pub min_freed_ratio: f64,
}

impl Default for CompactionHoldPolicy {
    fn default() -> Self {
        Self {
            growth_ratio: 0.1,
            retry_seconds: 1800.0,
            retry_max_seconds: 6.0 * 3600.0,
            min_freed_ratio: 0.1,
        }
    }
}

impl CompactionHoldPolicy {
    /// `holds` (`:399`).
    pub fn holds(
        &self,
        hold: Option<&CompactionHold>,
        prompt_tokens: i64,
        window: i64,
        now: f64,
    ) -> bool {
        let Some(hold) = hold else { return false };
        let grown =
            prompt_tokens as f64 >= hold.prompt_tokens as f64 + self.growth_ratio * window as f64;
        if grown {
            return false;
        }
        match hold.until {
            None => true,
            Some(until) => now < until,
        }
    }

    /// `after_failure` (`:407`).
    pub fn after_failure(
        &self,
        hold: Option<&CompactionHold>,
        prompt_tokens: i64,
        now: f64,
    ) -> CompactionHold {
        let failures = hold.map_or(0, |h| h.failures) + 1;
        // `min(retry_seconds * 2 ** (failures - 1), retry_max_seconds)`: the
        // power is an exact integer, so the product is exact up to the
        // float's own range.
        let doubled =
            self.retry_seconds * 2f64.powi(i32::try_from(failures - 1).unwrap_or(i32::MAX));
        let wait = py_min(doubled, self.retry_max_seconds);
        CompactionHold {
            prompt_tokens,
            failures,
            until: Some(now + wait),
            reason: "failed".to_string(),
        }
    }

    /// `after_pass` (`:412`): the hold after a pass that worked, `None`
    /// unless it left the prompt over the trigger or freed little.
    pub fn after_pass(
        &self,
        hold: Option<&CompactionHold>,
        prompt_before: i64,
        prompt_after: i64,
        trigger_tokens: i64,
    ) -> Option<CompactionHold> {
        let freed = prompt_before - prompt_after;
        if prompt_after >= trigger_tokens
            || (freed as f64) < self.min_freed_ratio * prompt_before as f64
        {
            let failures = hold.map_or(0, |h| h.failures) + 1;
            return Some(CompactionHold {
                prompt_tokens: prompt_after,
                failures,
                until: None,
                reason: "freed_little".to_string(),
            });
        }
        None
    }
}

/// `min(a, b)`: `b` only when it is smaller, as Python's `min` keeps the
/// first of equals and answers the first operand when a NaN is compared.
fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

// ---- rendering and splitting ------------------------------------------------------------

/// `text[start:stop]` over characters, with Python's slice rules.
fn py_slice(chars: &[char], start: Option<i64>, stop: Option<i64>) -> String {
    let len = chars.len() as i64;
    let bound = |value: i64| {
        if value < 0 {
            (value + len).max(0)
        } else {
            value.min(len)
        }
    };
    let from = start.map_or(0, bound);
    let to = stop.map_or(len, bound);
    if from >= to {
        return String::new();
    }
    chars[from as usize..to as usize].iter().collect()
}

/// `_clip_middle` (`:434`): `text` clipped in the middle past `limit`
/// characters.
pub fn clip_middle(text: &str, limit: i64) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len() as i64;
    if len <= limit {
        return text.to_string();
    }
    let half = limit.div_euclid(2);
    format!(
        "{} … [{} chars left out] … {}",
        py_slice(&chars, None, Some(half)),
        len - limit,
        py_slice(&chars, Some(half.saturating_neg()), None)
    )
}

/// `_summary_text` (`:441`): a compaction record's text without its
/// `compacted-turn` tags.
pub fn summary_text(message: &Message) -> String {
    static TAGS: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let tags =
        TAGS.get_or_init(|| Regex::new(r"</?compacted-turn[^>]*>").expect("a valid pattern"));
    py_strip(&tags.replace_all(&message.text(), "")).to_string()
}

/// `_is_users_turn` (`:445`): the user's own turn, not a tool result, the
/// loop's scaffolding or a compaction record.
pub fn is_users_turn(message: &Message) -> bool {
    if message.role != MessageRole::User || message.origin() != MessageOrigin::Conversation {
        return false;
    }
    if message
        .content_blocks
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolResult(_)))
    {
        return false;
    }
    match message.metadata.get(OPERATOR_WORDS_METADATA_KEY) {
        None => true,
        Some(marked) => *marked == Value::Bool(true),
    }
}

/// `leading_summaries` (`:454`): how many messages at the start of `history`
/// are compaction records.
pub fn leading_summaries(history: &[Arc<Message>]) -> usize {
    history
        .iter()
        .take_while(|message| message.origin() == MessageOrigin::Compaction)
        .count()
}

/// `render_for_summary` (`:466`): the previous summary and the rest of the
/// history, as text for the summariser.
pub fn render_for_summary(
    history: &[Arc<Message>],
    settings: &SessionCompactionSettings,
) -> SummaryInput {
    let start = leading_summaries(history);
    let previous = history[..start]
        .iter()
        .filter(|m| !is_ledger(m))
        .map(|m| summary_text(m))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut lines: Vec<String> = Vec::new();
    for message in &history[start..] {
        let origin = message.origin();
        if message.role == MessageRole::System
            || is_ledger(message)
            || SCAFFOLDING.contains(&origin)
        {
            continue;
        }
        if origin == MessageOrigin::Compaction {
            let text = summary_text(message);
            if !text.is_empty() {
                lines.push(format!("[summary of earlier turns] {text}"));
            }
            continue;
        }
        let users = is_users_turn(message);
        for block in &message.content_blocks {
            match block {
                ContentBlock::Text(block) => {
                    let text = py_strip(&block.text);
                    if text.is_empty() {
                        continue;
                    }
                    if users {
                        lines.push(format!("[user] {text}"));
                    } else if message.role == MessageRole::Assistant {
                        lines.push(format!(
                            "[assistant] {}",
                            clip_middle(text, settings.assistant_chars)
                        ));
                    } else {
                        // A user-role message that is not the user's own turn
                        // is a note, and long ones carry their result at the
                        // ends.
                        let label = if message.role == MessageRole::User {
                            "note"
                        } else {
                            message.role.as_str()
                        };
                        lines.push(format!(
                            "[{label}] {}",
                            clip_middle(text, settings.note_chars)
                        ));
                    }
                }
                ContentBlock::ToolUse(block) => {
                    lines.push(format!(
                        "[tool call] {} {}",
                        block.name,
                        clip_middle(&block.arguments_json, settings.tool_argument_chars)
                    ));
                }
                ContentBlock::ToolResult(block) => {
                    let body = py_strip(&block.content);
                    let flag = if block.is_error { " ERROR" } else { "" };
                    lines.push(format!(
                        "[tool result{flag}] {}",
                        clip_middle(body, settings.tool_result_chars)
                    ));
                }
                ContentBlock::Thinking(_) | ContentBlock::ImageRef(_) => {}
            }
        }
    }
    SummaryInput {
        previous,
        transcript: lines.join("\n"),
    }
}

/// `split_transcript` (`:518`): consecutive parts of `text` of at most
/// `limit_chars`, split on line ends. A single line longer than a part is
/// split inside.
pub fn split_transcript(text: &str, limit_chars: i64) -> Vec<String> {
    let limit = limit_chars.max(1) as usize;
    if text.chars().count() <= limit {
        return vec![text.to_string()];
    }
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut size = 0usize;
    for line in text.split('\n') {
        let mut line: Vec<char> = line.chars().collect();
        while line.len() > limit {
            if !current.is_empty() {
                parts.push(current.join("\n"));
                current.clear();
                size = 0;
            }
            parts.push(line[..limit].iter().collect());
            line.drain(..limit);
        }
        if size + line.len() + 1 > limit && !current.is_empty() {
            parts.push(current.join("\n"));
            current.clear();
            size = 0;
        }
        size += line.len() + 1;
        current.push(line.into_iter().collect());
    }
    if !current.is_empty() {
        parts.push(current.join("\n"));
    }
    parts
}

/// `_pack` (`:547`): consecutive notes grouped to stay within `limit`, at
/// least two to a group.
pub fn pack(notes: &[String], limit: i64) -> Vec<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut size = 0i64;
    for note in notes {
        let length = note.chars().count() as i64;
        match groups.last_mut() {
            Some(last) if size + length <= limit || last.len() < 2 => {
                last.push(note.clone());
                size += length;
            }
            _ => {
                groups.push(vec![note.clone()]);
                size = length;
            }
        }
    }
    groups
}

/// `_joined` (`:566`).
pub fn joined(notes: &[String]) -> String {
    notes
        .iter()
        .enumerate()
        .filter(|(_, text)| !text.is_empty())
        .map(|(i, text)| format!("<part {n}>\n{text}\n</part {n}>", n = i + 1))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `_with_base` (`:570`).
pub fn with_base(previous: &str, body: &str) -> String {
    if previous.is_empty() {
        return body.to_string();
    }
    format!("<previous-summary>\n{previous}\n</previous-summary>\n\n{body}")
}

/// `validate_sections` (`:576`): why `summary` is rejected, or an empty
/// string when every section appears once, in order.
pub fn validate_sections(summary: &str, sections: &[String]) -> String {
    let mut positions: Vec<usize> = Vec::new();
    for name in sections {
        let pattern = crate::runtime::text_analysis::pyre::compile(
            &format!(r"(?mi)^##\s+{}\s*$", regex::escape(name)),
            false,
        )
        .expect("an escaped name is a valid pattern");
        let found: Vec<_> = pattern.find_iter(summary).collect();
        if found.len() != 1 {
            return format!(
                "section '## {name}' appears {} times (expected once)",
                found.len()
            );
        }
        positions.push(found[0].start());
    }
    let mut sorted = positions.clone();
    sorted.sort_unstable();
    if positions != sorted {
        return "sections are out of order".to_string();
    }
    String::new()
}

/// `session_compaction_cut` (`:590`): where the kept tail starts - at least
/// the requested tail, beginning at a turn boundary.
pub fn session_compaction_cut(
    history: &[Arc<Message>],
    keep_recent_messages: i64,
    keep_recent_tokens: i64,
    rc: Option<&LoopConstants>,
) -> usize {
    if keep_recent_messages <= 0 && keep_recent_tokens <= 0 {
        return history.len();
    }
    let total = history.len() as i64;
    let mut cut = total;
    if keep_recent_messages > 0 {
        cut = cut.min((total - keep_recent_messages).max(0));
    }
    if keep_recent_tokens > 0 {
        let default = LoopConstants::default();
        let constants = rc.unwrap_or(&default);
        let mut used = 0i64;
        let mut index = history.len();
        while index > 0 {
            used += estimate_message_tokens(&history[index - 1], constants);
            if used > keep_recent_tokens {
                break;
            }
            index -= 1;
        }
        cut = cut.min(index as i64);
    }
    let mut cut = cut as usize;
    while cut > 0 && !is_users_turn(&history[cut]) {
        cut -= 1;
    }
    cut
}

/// `_operator_passages` (`:629`): the operator's passages of `history`, a
/// passage said again counted where it was said last, the last `keep`.
pub fn operator_passages(history: &[Arc<Message>], keep: i64) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for message in history {
        if is_ledger(message) {
            continue;
        }
        found.extend(operator_words(message, &is_users_turn));
    }
    // A passage said again moves to where it was said last.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut unique: Vec<&String> = Vec::new();
    for passage in found.iter().rev() {
        if seen.insert(passage.as_str()) {
            unique.push(passage);
        }
    }
    unique.reverse();
    if keep <= 0 {
        return Vec::new();
    }
    let keep = keep as usize;
    let skip = unique.len().saturating_sub(keep);
    unique[skip..].iter().map(|p| (*p).clone()).collect()
}
