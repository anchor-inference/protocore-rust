// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/run_tool_preconditions.py @ 5e0f073:
//! the tools a run MUST call before it may answer.
//!
//! `QueryEngineConfig.tool_preconditions` is an ordered tuple of entries;
//! progress is an index into it (a repeated tool is forced again), counted
//! by SUCCESSFUL calls only. Attempts are bounded by
//! `rc.run_tool_precondition_max_attempts`; on exhaustion the run fails
//! naming the tool and its last error. The counters are the engine's
//! private attributes (`_tool_precondition_index`, `_calls`, `_attempts`,
//! `_last_error`), here the module's [`RunPreconditionState`] slot.

use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolPrecondition};
use crate::ports::PortError;
use crate::ports::engine_view::HistorySnapshot;
use crate::runtime::query_engine::QueryEngine;
use crate::runtime::query_engine::TurnError;
use crate::runtime::query_engine::history::this_run_messages;
use crate::runtime::text_analysis::pystr;

/// The engine's precondition progress (`query_engine.py:1671-1674`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunPreconditionState {
    /// `_tool_precondition_index`: the entry being worked on.
    pub index: i64,
    /// `_tool_precondition_calls`: successful calls of the current entry.
    pub calls: i64,
    /// `_tool_precondition_attempts`: consecutive unproductive attempts.
    pub attempts: i64,
    /// `_tool_precondition_last_error`.
    pub last_error: Option<String>,
}

impl RunPreconditionState {
    /// The snapshot's keys for the progress (`query_engine.py:3298-3301`).
    pub fn snapshot_fields(&self) -> Vec<(&'static str, serde_json::Value)> {
        use serde_json::Value;
        vec![
            ("tool_precondition_index", Value::from(self.index)),
            ("tool_precondition_calls", Value::from(self.calls)),
            ("tool_precondition_attempts", Value::from(self.attempts)),
            (
                "tool_precondition_last_error",
                self.last_error.clone().map_or(Value::Null, Value::String),
            ),
        ]
    }
}

/// `IndexError: tuple index out of range`: `entries[index]` of
/// `current_entry` with an index before the start of the tuple, which a
/// restored snapshot or a host's write can leave in the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("tuple index out of range")]
pub struct IndexOutOfRange;

/// The exception chain of an `IndexError`.
const INDEX_ERROR_CLASSES: [&str; 3] = [
    "builtins.IndexError",
    "builtins.LookupError",
    "builtins.Exception",
];

impl From<IndexOutOfRange> for PortError {
    fn from(error: IndexOutOfRange) -> Self {
        PortError::exception(INDEX_ERROR_CLASSES, error.to_string())
    }
}

impl From<IndexOutOfRange> for crate::runtime::turn_policies::PolicyStop {
    fn from(error: IndexOutOfRange) -> Self {
        Self::Port(error.into())
    }
}

impl From<IndexOutOfRange> for TurnError {
    fn from(error: IndexOutOfRange) -> Self {
        TurnError::Port(error.into())
    }
}

/// `current_entry(engine)` (`run_tool_preconditions.py:52`) over the
/// entries and the state.
pub fn current_entry_of<'a>(
    entries: &'a [ToolPrecondition],
    state: &RunPreconditionState,
) -> Result<Option<&'a ToolPrecondition>, IndexOutOfRange> {
    Ok(entry_position(entries, state)?.map(|at| &entries[at]))
}

/// Where `entries[index]` is when `index < len(entries)`: a negative index
/// (only a host's write or a snapshot can make one) reads from the end, as a
/// tuple index does, and one before the start is the reference's
/// `IndexError`.
pub fn entry_position(
    entries: &[ToolPrecondition],
    state: &RunPreconditionState,
) -> Result<Option<usize>, IndexOutOfRange> {
    let len = entries.len() as i64;
    if state.index >= len {
        return Ok(None);
    }
    let at = if state.index < 0 {
        // `len` is at most `isize::MAX`, so the sum cannot overflow; a
        // snapshot's index is held to the counters' range and a host's
        // write to an `i64`.
        state.index.saturating_add(len)
    } else {
        state.index
    };
    match usize::try_from(at) {
        Ok(at) => Ok(Some(at)),
        Err(_) => Err(IndexOutOfRange),
    }
}

/// `_clip_error(engine, error)` (`:225`): stripped, then cut to `limit`
/// characters.
pub fn clip_error(error: &str, limit: i64) -> String {
    let text = pystr::strip(error);
    let limit = usize::try_from(limit).unwrap_or(0);
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        text.chars().take(limit).collect()
    }
}

/// `charge_attempt(engine, error=)` (`:72`) over the entries and the state.
pub fn charge_attempt_of(
    entries: &[ToolPrecondition],
    state: &mut RunPreconditionState,
    error: Option<&str>,
    error_max_chars: i64,
) -> Result<(), IndexOutOfRange> {
    if current_entry_of(entries, state)?.is_none() {
        return Ok(());
    }
    state.attempts += 1;
    if let Some(error) = error.filter(|e| !e.is_empty()) {
        state.last_error = Some(clip_error(error, error_max_chars));
    }
    Ok(())
}

/// `observe_tool_result(engine, tool_call, content, is_error=)` (`:94`)
/// over the entries and the state.
pub fn observe_tool_result_of(
    entries: &[ToolPrecondition],
    state: &mut RunPreconditionState,
    tool_name: &str,
    content: &str,
    is_error: bool,
    error_max_chars: i64,
) -> Result<(), IndexOutOfRange> {
    let Some(entry) = current_entry_of(entries, state)? else {
        return Ok(());
    };
    if tool_name != entry.tool {
        return Ok(());
    }
    if is_error {
        state.last_error = Some(clip_error(content, error_max_chars));
        return Ok(());
    }
    let required = entry.calls;
    state.calls += 1;
    state.attempts = 0;
    state.last_error = None;
    if state.calls >= required {
        state.index += 1;
        state.calls = 0;
    }
    Ok(())
}

/// `is_exhausted(engine)` (`:192`).
pub fn is_exhausted_of(
    entries: &[ToolPrecondition],
    state: &RunPreconditionState,
    max_attempts: i64,
) -> Result<bool, IndexOutOfRange> {
    Ok(current_entry_of(entries, state)?.is_some() && state.attempts >= max_attempts)
}

/// `failure_message(engine)` (`:202`). `repr` is Python's `repr` of the
/// tool name.
pub fn failure_message_of(
    entries: &[ToolPrecondition],
    state: &RunPreconditionState,
    repr: &dyn Fn(&str) -> String,
) -> Result<String, IndexOutOfRange> {
    let Some(entry) = current_entry_of(entries, state)? else {
        return Ok("tool precondition unsatisfied".to_owned());
    };
    let detail = match state.last_error.as_deref().filter(|e| !e.is_empty()) {
        Some(last_error) => format!("last error: {last_error}"),
        None => "the tool was never called successfully and reported no error".to_owned(),
    };
    Ok(format!(
        "tool precondition {} was not satisfied after {} forced attempt(s) ({} of {} successful \
         call(s)); {detail}",
        repr(&entry.tool),
        state.attempts,
        state.calls,
        entry.calls
    ))
}

/// `_tool_name_in_history(engine, tool_call_id)` (`:174`): the name of the
/// call as this run's messages record it, the latest first; `""` when none.
pub fn tool_name_in_history(history: &HistorySnapshot, tool_call_id: &str) -> String {
    tool_name_in_messages(this_run_messages(history), tool_call_id)
}

/// The name of the call in `messages`, the latest first; `""` when none.
pub fn tool_name_in_messages<'a, I>(messages: I, tool_call_id: &str) -> String
where
    I: IntoIterator<Item = &'a Message>,
{
    let messages: Vec<&Message> = messages.into_iter().collect();
    for message in messages.into_iter().rev() {
        for block in &message.content_blocks {
            if let ContentBlock::ToolUse(block) = block
                && block.tool_call_id == tool_call_id
            {
                return block.name.clone();
            }
        }
    }
    String::new()
}

/// The `(tool_call_id, content, is_error)` of every result of a tool
/// message a caller injected, in order (`observe_injected_result_message`,
/// `:125`): nothing for another role.
pub fn injected_results(message: &Message) -> Vec<(&str, &str, bool)> {
    if message.role != MessageRole::Tool {
        return Vec::new();
    }
    message
        .content_blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult(r) => {
                Some((r.tool_call_id.as_str(), r.content.as_str(), r.is_error))
            }
            _ => None,
        })
        .collect()
}

// ---- over the engine --------------------------------------------------------

fn with_slot<R>(engine: &QueryEngine, f: impl FnOnce(&mut RunPreconditionState) -> R) -> R {
    engine.slots().with_unwitnessed(f)
}

/// The engine's progress, copied.
pub fn state(engine: &QueryEngine) -> RunPreconditionState {
    with_slot(engine, |s| s.clone())
}

/// Replace the engine's progress (a restore, a host's write).
pub fn set_state(engine: &QueryEngine, state: RunPreconditionState) {
    with_slot(engine, |s| *s = state);
}

/// Change the engine's progress in place (a host's write of one counter).
pub fn update_state(engine: &QueryEngine, f: impl FnOnce(&mut RunPreconditionState)) {
    with_slot(engine, f);
}

/// `current_entry(engine)` (`:52`).
pub fn current_entry(engine: &QueryEngine) -> Result<Option<ToolPrecondition>, IndexOutOfRange> {
    let config = engine.config();
    with_slot(engine, |s| {
        Ok(current_entry_of(&config.tool_preconditions, s)?.cloned())
    })
}

/// `outstanding_tool(engine)` (`:66`).
pub fn outstanding_tool(engine: &QueryEngine) -> Result<Option<String>, IndexOutOfRange> {
    Ok(current_entry(engine)?.map(|entry| entry.tool))
}

/// `charge_attempt(engine, error=)` (`:72`).
pub fn charge_attempt(engine: &QueryEngine, error: Option<&str>) -> Result<(), IndexOutOfRange> {
    let config = engine.config();
    with_slot(engine, |s| {
        charge_attempt_of(
            &config.tool_preconditions,
            s,
            error,
            config.rc.run_tool_precondition_error_max_chars,
        )
    })
}

/// `observe_tool_result(engine, tool_call, content, is_error=)` (`:94`).
pub fn observe_tool_result(
    engine: &QueryEngine,
    tool_name: &str,
    content: &str,
    is_error: bool,
) -> Result<(), IndexOutOfRange> {
    let config = engine.config();
    with_slot(engine, |s| {
        observe_tool_result_of(
            &config.tool_preconditions,
            s,
            tool_name,
            content,
            is_error,
            config.rc.run_tool_precondition_error_max_chars,
        )
    })
}

/// `observe_injected_result_message(engine, message)` (`:125`).
pub fn observe_injected_result_message(
    engine: &QueryEngine,
    message: &Message,
) -> Result<(), IndexOutOfRange> {
    let history = engine.history();
    observe_injected(engine, message, &history)
}

/// [`observe_injected_result_message`] of a message about to be appended
/// to the history: the names are looked up in the history as it will be
/// once `message` is its last message, so the fold can run before the
/// append and the append and the turn count share one hold of the state.
pub fn observe_injected_result_before_append(
    engine: &QueryEngine,
    message: &Message,
) -> Result<(), IndexOutOfRange> {
    let history = engine.history().pushed(message.clone());
    observe_injected(engine, message, &history)
}

fn observe_injected(
    engine: &QueryEngine,
    message: &Message,
    history: &HistorySnapshot,
) -> Result<(), IndexOutOfRange> {
    let results = injected_results(message);
    if results.is_empty() {
        return Ok(());
    }
    for (tool_call_id, content, is_error) in results {
        let name = tool_name_in_history(history, tool_call_id);
        if name.is_empty() {
            continue;
        }
        observe_tool_result(engine, &name, content, is_error)?;
    }
    Ok(())
}

/// `is_exhausted(engine)` (`:192`).
pub fn is_exhausted(engine: &QueryEngine) -> Result<bool, IndexOutOfRange> {
    let config = engine.config();
    with_slot(engine, |s| {
        is_exhausted_of(
            &config.tool_preconditions,
            s,
            config.rc.run_tool_precondition_max_attempts,
        )
    })
}

/// `failure_message(engine)` (`:202`), the tool name quoted as `repr` of
/// a `str` writes it.
pub fn failure_message(engine: &QueryEngine) -> Result<String, IndexOutOfRange> {
    let config = engine.config();
    with_slot(engine, |s| {
        failure_message_of(
            &config.tool_preconditions,
            s,
            &crate::prompts::value::str_repr,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<ToolPrecondition> {
        vec![
            ToolPrecondition {
                tool: "Search".into(),
                calls: 2,
            },
            ToolPrecondition {
                tool: "Read".into(),
                calls: 1,
            },
        ]
    }

    #[test]
    fn successes_advance_and_errors_are_kept() {
        let e = entries();
        let mut s = RunPreconditionState::default();
        observe_tool_result_of(&e, &mut s, "Other", "x", false, 10).unwrap();
        assert_eq!(s, RunPreconditionState::default());
        charge_attempt_of(&e, &mut s, Some("  not on the surface  "), 6).unwrap();
        assert_eq!(s.attempts, 1);
        assert_eq!(s.last_error.as_deref(), Some("not on"));
        observe_tool_result_of(&e, &mut s, "Search", "boom", true, 10).unwrap();
        assert_eq!(s.last_error.as_deref(), Some("boom"));
        observe_tool_result_of(&e, &mut s, "Search", "ok", false, 10).unwrap();
        assert_eq!((s.index, s.calls, s.attempts), (0, 1, 0));
        observe_tool_result_of(&e, &mut s, "Search", "ok", false, 10).unwrap();
        assert_eq!((s.index, s.calls), (1, 0));
        observe_tool_result_of(&e, &mut s, "Read", "ok", false, 10).unwrap();
        assert!(current_entry_of(&e, &s).unwrap().is_none());
        charge_attempt_of(&e, &mut s, None, 10).unwrap();
        assert_eq!(s.attempts, 0);
    }

    #[test]
    fn exhaustion_names_the_tool_and_the_last_error() {
        let e = entries();
        let s = RunPreconditionState {
            index: 0,
            calls: 1,
            attempts: 3,
            last_error: None,
        };
        assert!(is_exhausted_of(&e, &s, 3).unwrap());
        assert!(!is_exhausted_of(&e, &s, 4).unwrap());
        let repr = |t: &str| format!("'{t}'");
        assert_eq!(
            failure_message_of(&e, &s, &repr).unwrap(),
            "tool precondition 'Search' was not satisfied after 3 forced attempt(s) (1 of 2 \
             successful call(s)); the tool was never called successfully and reported no error"
        );
        let done = RunPreconditionState { index: 2, ..s };
        assert_eq!(
            failure_message_of(&e, &done, &repr).unwrap(),
            "tool precondition unsatisfied"
        );
    }

    /// `entries[index]` with an index before the start of the tuple is an
    /// `IndexError` in every function that reads the current entry; an index
    /// in `-len..0` reads from the end, as a tuple does.
    #[test]
    fn an_index_before_the_start_of_the_entries_is_an_index_error() {
        let e = entries();
        let at = |index: i64| RunPreconditionState {
            index,
            ..RunPreconditionState::default()
        };
        assert_eq!(entry_position(&e, &at(-1)), Ok(Some(1)));
        assert_eq!(entry_position(&e, &at(-2)), Ok(Some(0)));
        assert_eq!(entry_position(&e, &at(2)), Ok(None));
        assert_eq!(entry_position(&e, &at(i64::MAX)), Ok(None));
        for index in [-3, -100, i64::MIN, -(1 << 53)] {
            let mut s = at(index);
            assert_eq!(entry_position(&e, &s), Err(IndexOutOfRange), "{index}");
            assert!(current_entry_of(&e, &s).is_err());
            assert!(charge_attempt_of(&e, &mut s, None, 10).is_err());
            assert!(observe_tool_result_of(&e, &mut s, "Search", "ok", false, 10).is_err());
            assert!(is_exhausted_of(&e, &s, 1).is_err());
            assert!(failure_message_of(&e, &s, &|t: &str| t.to_owned()).is_err());
            assert_eq!(s, at(index), "a failed read changed nothing");
        }
        // No entries at all: every negative index is out of range.
        assert_eq!(entry_position(&[], &at(-1)), Err(IndexOutOfRange));
        assert_eq!(entry_position(&[], &at(0)), Ok(None));
        assert_eq!(IndexOutOfRange.to_string(), "tuple index out of range");
    }
}
