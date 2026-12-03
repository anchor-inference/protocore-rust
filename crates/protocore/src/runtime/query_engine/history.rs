// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ ea08fcd: what the
//! engine reads off its history — the admission of `run()` (`:2018-2041`),
//! `_history_can_be_continued` (`:1972`), `latest_user_message` (`:4320`).
//!
//! Every function takes a [`HistorySnapshot`]: the caller reads the history
//! once (three reference counts) and nothing is copied.

use std::collections::HashSet;
use std::sync::Arc;

use crate::contracts::types::{
    ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY, SYNTHETIC_RECOVERY_METADATA_KEY,
};
use crate::ports::history::HistorySnapshot;

/// The `ValueError`s of `run(initial_message=None)` (`query_engine.py:2023-2035`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AdmissionError {
    #[error(
        "run(initial_message=None) needs a non-empty history to continue from, but history is empty."
    )]
    /// The history is empty.
    EmptyHistory,
    #[error(
        "run(initial_message=None) continues against the existing history, which must end with a 'user' message, a tool result, or an assistant tool call still awaiting one; the last message is role '{0}'."
    )]
    /// The history ends where a continuation cannot start; the text says why.
    NotContinuable(String),
    /// `IndexError`: a tool result the caller brings is folded into the
    /// run's precondition progress, and the index is before the start of
    /// the entries.
    #[error("tuple index out of range")]
    PreconditionIndex,
}

/// `latest_user_message`: the last `user` message, scanning from the end.
pub fn latest_user_message(history: &HistorySnapshot) -> Option<Arc<Message>> {
    (0..history.len())
        .rev()
        .filter_map(|i| history.get_shared(i))
        .find(|m| m.role == MessageRole::User)
        .cloned()
}

/// `_history_can_be_continued()` (`query_engine.py:1972-1989`). The history
/// must not be empty (the caller checks first, as `run` does).
pub fn history_can_be_continued(history: &HistorySnapshot) -> bool {
    let Some(last) = history.last() else {
        return false;
    };
    if last.role == MessageRole::User {
        return true;
    }
    if last
        .content_blocks
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolResult(_)))
    {
        return true;
    }
    if last.role != MessageRole::Assistant {
        return false;
    }
    let mut settled: HashSet<&str> = HashSet::new();
    for message in history.iter() {
        for block in &message.content_blocks {
            if let ContentBlock::ToolResult(r) = block {
                settled.insert(r.tool_call_id.as_str());
            }
        }
    }
    last.content_blocks.iter().any(|b| match b {
        ContentBlock::ToolUse(u) => !settled.contains(u.tool_call_id.as_str()),
        _ => false,
    })
}

/// `not text.strip()`: every character is whitespace as `str.isspace`
/// counts it (which adds the separators U+001C..U+001F to Unicode's).
pub fn py_blank(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn truthy(value: Option<&serde_json::Value>) -> bool {
    use serde_json::Value;
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `_this_run_messages` (`runtime/query.py:7690-7721`): the history without
/// the turns seeded from earlier runs of the session.
pub fn this_run_messages(history: &HistorySnapshot) -> impl Iterator<Item = &Message> {
    history.iter().filter(|m| {
        m.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY) != Some(&serde_json::Value::Bool(true))
    })
}

/// `_this_run_model_turns` (`runtime/query.py:8616`).
pub fn this_run_model_turns(history: &HistorySnapshot) -> impl Iterator<Item = &Message> {
    this_run_messages(history).filter(|m| {
        m.role == MessageRole::Assistant
            && !truthy(m.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY))
            && m.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
                != Some(&serde_json::Value::Bool(true))
    })
}

/// `run_has_final_answer` (`runtime/query.py:8652`), which
/// `QueryEngine.has_final_answer` (`query_engine.py:2441`) returns.
pub fn run_has_final_answer(history: &HistorySnapshot) -> bool {
    this_run_model_turns(history).any(|m| {
        m.content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::Text(t) if !py_blank(&t.text)))
    })
}

/// The check of `run(None)` before anything is appended
/// (`query_engine.py:2023-2035`).
pub fn check_continuation(history: &HistorySnapshot) -> Result<(), AdmissionError> {
    if history.is_empty() {
        return Err(AdmissionError::EmptyHistory);
    }
    if !history_can_be_continued(history) {
        let role = history.last().map(|m| m.role.as_str()).unwrap_or_default();
        return Err(AdmissionError::NotContinuable(role.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{ToolResultBlock, ToolUseBlock};

    fn text(role: MessageRole, t: &str) -> Message {
        Message::text_message(role, t)
    }

    #[test]
    fn continuation_rules() {
        let empty = HistorySnapshot::new();
        assert_eq!(
            check_continuation(&empty),
            Err(AdmissionError::EmptyHistory)
        );
        let h: HistorySnapshot = [text(MessageRole::User, "q")].into_iter().collect();
        assert!(check_continuation(&h).is_ok());
        let h = h.pushed(text(MessageRole::Assistant, "a"));
        let err = check_continuation(&h).unwrap_err();
        assert_eq!(
            err.to_string(),
            "run(initial_message=None) continues against the existing history, which must end with a 'user' message, a tool result, or an assistant tool call still awaiting one; the last message is role 'assistant'."
        );
        let call = Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: "c1".into(),
                name: "t".into(),
                arguments_json: "{}".into(),
            })],
        );
        let h = h.pushed(call.clone());
        assert!(history_can_be_continued(&h));
        let mut result = ToolResultBlock::new("c1", "ok");
        let settled = h.pushed(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(result.clone())],
        ));
        assert!(history_can_be_continued(&settled));
        result.tool_call_id = "c0".into();
        let answered = settled.pushed(call);
        assert!(!history_can_be_continued(&answered));
        assert_eq!(
            latest_user_message(&answered).unwrap().text(),
            "q".to_string()
        );
    }
}
