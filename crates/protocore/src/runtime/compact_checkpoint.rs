// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/compact_checkpoint.py @ 0e80b0c.
//!
//! Compaction as a retained-tail checkpoint the next LLM request cannot read
//! through. The history is read as a [`HistorySnapshot`]; the request view
//! [`apply_checkpoint`] builds shares every retained message with it.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{
    ToolRoleMap, WORKSPACE_INSPECTION_ROLES, WORKSPACE_MUTATION_ROLES,
};
use crate::contracts::types::{
    COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, Message, MessageRole, TextBlock,
};
use crate::ports::engine_view::HistorySnapshot;

/// How many characters of a call's arguments a file-op fact keeps
/// (`compact_checkpoint.py:104`).
pub const FILE_OP_FACT_ARGUMENT_CHARS: i64 = 200;

/// The `reason` of a checkpoint that names none.
pub const DEFAULT_CHECKPOINT_REASON: &str = "manual";

/// `tracked_tool_names(rc, roles=EMPTY_TOOL_ROLE_MAP)`: the configured names,
/// or every workspace tool of the host's roles, sorted.
pub fn tracked_tool_names(rc: &LoopConstants, roles: &ToolRoleMap) -> Vec<String> {
    if !rc.compaction_tracked_tool_names.is_empty() {
        return rc.compaction_tracked_tool_names.clone();
    }
    let mut wanted =
        Vec::with_capacity(WORKSPACE_MUTATION_ROLES.len() + WORKSPACE_INSPECTION_ROLES.len());
    wanted.extend_from_slice(&WORKSPACE_MUTATION_ROLES);
    wanted.extend_from_slice(&WORKSPACE_INSPECTION_ROLES);
    // `names_with` is a sorted set already, as `sorted(...)` makes it.
    roles.names_with(&wanted).into_iter().collect()
}

/// A checkpoint (`compact_checkpoint.py:38`, a mutable dataclass).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactCheckpoint {
    /// The checkpoint's id.
    pub entry_id: String,
    /// The summary of what it replaces.
    pub summary: String,
    /// The index of the first message kept after it.
    pub retained_from_index: i64,
    /// Facts about file operations kept verbatim beside the summary.
    pub file_op_facts: Vec<String>,
    /// The instructions the summary was written with.
    pub instructions: String,
    /// Why the checkpoint was taken (`manual`, `auto`, ...).
    pub reason: String,
}

impl CompactCheckpoint {
    /// `to_dict()`, keys in the reference's order.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("entry_id".into(), Value::from(self.entry_id.clone()));
        out.insert("summary".into(), Value::from(self.summary.clone()));
        out.insert(
            "retained_from_index".into(),
            Value::from(self.retained_from_index),
        );
        out.insert(
            "file_op_facts".into(),
            Value::Array(
                self.file_op_facts
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        out.insert(
            "instructions".into(),
            Value::from(self.instructions.clone()),
        );
        out.insert("reason".into(), Value::from(self.reason.clone()));
        out
    }

    /// `from_dict(raw)` over a JSON row. A missing field takes the value a
    /// checkpoint without it would carry; `str()` of a non-string is the
    /// reference's text of that JSON value.
    pub fn from_dict(raw: &Map<String, Value>) -> Self {
        let index = match raw.get("retained_from_index") {
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
            _ => 0,
        };
        let facts = match raw.get("file_op_facts") {
            Some(Value::Array(items)) => items.iter().map(json_str).collect(),
            _ => Vec::new(),
        };
        let text = |key: &str, default: &str| -> String {
            raw.get(key).map_or_else(|| default.to_string(), json_str)
        };
        Self {
            entry_id: text("entry_id", ""),
            summary: text("summary", ""),
            retained_from_index: index,
            file_op_facts: facts,
            instructions: text("instructions", ""),
            reason: text("reason", DEFAULT_CHECKPOINT_REASON),
        }
    }
}

/// A checkpoint as an engine holds it: one value every holder shares, as the
/// pin's engine holds one `CompactCheckpoint` object (`query_engine.py:1606`)
/// that the host may hold too. A field changed through one holder is what
/// every other one reads; an engine that takes another checkpoint lets go of
/// this one, which keeps what it has. A clone is another holder of the same
/// value; two holders compare by value.
#[derive(Clone)]
pub struct SharedCheckpoint(Arc<crate::exec::lock::LevelLock<CompactCheckpoint>>);

impl SharedCheckpoint {
    /// A shared cell of `checkpoint`.
    pub fn new(checkpoint: CompactCheckpoint) -> Self {
        Self(Arc::new(crate::exec::lock::LevelLock::new(
            crate::exec::lock::Level::Cell,
            checkpoint,
        )))
    }

    /// The value as it is now.
    pub fn get(&self) -> CompactCheckpoint {
        self.0.with(|checkpoint| checkpoint.clone())
    }

    /// Read or change the value in place.
    pub fn with<R>(&self, f: impl FnOnce(&mut CompactCheckpoint) -> R) -> R {
        self.0.with(f)
    }

    /// Whether `other` holds this very value.
    pub fn same(&self, other: &SharedCheckpoint) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl PartialEq for SharedCheckpoint {
    fn eq(&self, other: &Self) -> bool {
        self.same(other) || self.get() == other.get()
    }
}

impl Eq for SharedCheckpoint {}

impl std::fmt::Debug for SharedCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.get().fmt(f)
    }
}

/// `str(value)` of a JSON value as Python reads it back.
fn json_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => crate::prompts::float_repr(f),
            _ => n.to_string(),
        },
        other => crate::prompts::py_str(&crate::prompts::from_json(other)).unwrap_or_default(),
    }
}

/// `collect_file_op_facts(history, tracked_tool_names=())`: one line per
/// tracked call of an assistant message, `name:args[:200]`.
pub fn collect_file_op_facts<'a>(
    history: impl IntoIterator<Item = &'a Message>,
    tracked: &[String],
) -> Vec<String> {
    let mut facts = Vec::new();
    if tracked.is_empty() {
        return facts;
    }
    for message in history {
        if message.role != MessageRole::Assistant {
            continue;
        }
        for block in &message.content_blocks {
            // `getattr(block, "name", "")`: only a tool call has a name.
            let ContentBlock::ToolUse(call) = block else {
                continue;
            };
            if tracked.contains(&call.name) {
                let args = super::tool_result_split::py_head(
                    &call.arguments_json,
                    FILE_OP_FACT_ARGUMENT_CHARS,
                );
                facts.push(format!("{}:{args}", call.name));
            }
        }
    }
    facts
}

/// `build_checkpoint(history, *, keep_recent_turns, instructions, reason,
/// enabled, tracked_tool_names=())`.
pub fn build_checkpoint(
    history: &HistorySnapshot,
    keep_recent_turns: i64,
    instructions: &str,
    reason: &str,
    enabled: bool,
    tracked: &[String],
) -> Result<Option<CompactCheckpoint>, CheckpointError> {
    if !enabled {
        return Ok(None);
    }
    let user_indexes: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == MessageRole::User)
        .map(|(index, _)| index)
        .collect();
    let count = i64::try_from(user_indexes.len()).unwrap_or(i64::MAX);
    let retained = if count <= keep_recent_turns {
        0
    } else {
        // `user_indexes[-keep_recent_turns]`: a zero or negative count reads
        // from the front, as Python's indexing does.
        let at = if keep_recent_turns > 0 {
            count - keep_recent_turns
        } else {
            -keep_recent_turns
        };
        usize::try_from(at)
            .ok()
            .and_then(|at| user_indexes.get(at))
            .copied()
            .ok_or(CheckpointError::IndexOutOfRange)?
    };
    let dropped = history.iter().take(retained);
    let mut summary = format!("compacted {retained} messages");
    if !instructions.is_empty() {
        summary.push_str("; focus: ");
        summary.push_str(instructions);
    }
    Ok(Some(CompactCheckpoint {
        entry_id: format!("ckpt_{}_{retained}", history.len()),
        summary,
        retained_from_index: i64::try_from(retained).unwrap_or(i64::MAX),
        file_op_facts: collect_file_op_facts(dropped, tracked),
        instructions: instructions.to_string(),
        reason: reason.to_string(),
    }))
}

/// What `build_checkpoint` raises: a negative `keep_recent_turns` that
/// reads past the user turns (`user_indexes[-keep_recent_turns]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CheckpointError {
    /// `keep_recent_turns` reads past the user turns.
    #[error("IndexError: list index out of range")]
    IndexOutOfRange,
}

/// The summary message a checkpoint puts in front of its retained tail.
pub fn checkpoint_message(checkpoint: &CompactCheckpoint) -> Message {
    let mut body = checkpoint.summary.clone();
    if !checkpoint.file_op_facts.is_empty() {
        body.push_str("\nfile-ops:\n");
        body.push_str(&checkpoint.file_op_facts.join("\n"));
    }
    let mut message = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(body))],
    );
    message.metadata.insert(
        COMPACTION_SUMMARY_METADATA_KEY.to_string(),
        Value::Bool(true),
    );
    message
}

/// The first index of the retained tail, `history[retained_from_index:]`
/// with Python's slice rules.
pub fn retained_start(len: usize, retained_from_index: i64) -> usize {
    if retained_from_index >= 0 {
        usize::try_from(retained_from_index)
            .unwrap_or(usize::MAX)
            .min(len)
    } else {
        let back = usize::try_from(retained_from_index.unsigned_abs()).unwrap_or(usize::MAX);
        len.saturating_sub(back)
    }
}

/// `apply_checkpoint(history, checkpoint)`: the summary and the retained
/// tail, the tail's messages shared with `history`. Persist is untouched.
pub fn apply_checkpoint(
    history: &HistorySnapshot,
    checkpoint: Option<&CompactCheckpoint>,
) -> HistorySnapshot {
    let Some(checkpoint) = checkpoint else {
        return history.clone();
    };
    let start = retained_start(history.len(), checkpoint.retained_from_index);
    let mut out = HistorySnapshot::new();
    out.push(Arc::new(checkpoint_message(checkpoint)));
    for index in start..history.len() {
        if let Some(message) = history.get_shared(index) {
            out.push(Arc::clone(message));
        }
    }
    out
}

/// `overflow_should_compact(*, used_tokens, window, rc)`.
pub fn overflow_should_compact(used_tokens: i64, window: i64, rc: &LoopConstants) -> bool {
    used_tokens > (window - rc.compaction_reserve_tokens).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::ToolUseBlock;

    fn call(name: &str, args: &str) -> Message {
        Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: "c".into(),
                name: name.into(),
                arguments_json: args.into(),
            })],
        )
    }

    #[test]
    fn checkpoint_keeps_the_recent_user_turns() {
        let history: HistorySnapshot = vec![
            Message::text_message(MessageRole::User, "a"),
            call("Write", &"x".repeat(300)),
            Message::text_message(MessageRole::User, "b"),
            Message::text_message(MessageRole::User, "c"),
        ]
        .into();
        let tracked = vec!["Write".to_string()];
        let ckpt = build_checkpoint(&history, 2, "", "manual", true, &tracked)
            .unwrap()
            .unwrap();
        assert_eq!(ckpt.retained_from_index, 2);
        assert_eq!(ckpt.entry_id, "ckpt_4_2");
        assert_eq!(ckpt.summary, "compacted 2 messages");
        assert_eq!(
            ckpt.file_op_facts,
            vec![format!("Write:{}", "x".repeat(200))]
        );
        let view = apply_checkpoint(&history, Some(&ckpt));
        assert_eq!(view.len(), 3);
        assert!(Arc::ptr_eq(
            view.get_shared(1).unwrap(),
            history.get_shared(2).unwrap()
        ));
        assert_eq!(
            build_checkpoint(&history, 2, "", "manual", false, &tracked),
            Ok(None)
        );
    }

    #[test]
    fn dict_round_trip_and_partial_rows() {
        let ckpt = CompactCheckpoint {
            entry_id: "e".into(),
            summary: "s".into(),
            retained_from_index: 3,
            file_op_facts: vec!["f".into()],
            instructions: "i".into(),
            reason: "r".into(),
        };
        assert_eq!(CompactCheckpoint::from_dict(&ckpt.to_dict()), ckpt);
        let partial = CompactCheckpoint::from_dict(&Map::new());
        assert_eq!(partial.reason, "manual");
        assert_eq!(partial.retained_from_index, 0);
    }
}
