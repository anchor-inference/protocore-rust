// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/types.py @ 5e0f073.
//!
//! The pure-core type system: messages and their content blocks, tool calls
//! and results, run records and the small value types around them. A model
//! of the reference is a Rust struct here whose serde form is the
//! reference's `model_dump(mode="json")` (field order, omitted keys, the
//! computed `origin` of a message) and whose reading is Pydantic's JSON lax
//! mode ([`lax`], [`Timestamp`]). What Pydantic checks beyond the types - the
//! field validators, `ge=`, caps - is each model's `validate()`; the
//! [`ContractModel`] trait reads a JSON value and validates it in one step.

pub mod blocks;
pub mod lax;
pub mod records;
pub mod timestamp;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use blocks::{
    ContentBlock, ImageRefBlock, Message, TextBlock, ThinkingBlock, ToolResultBlock,
    ToolResultImage, ToolUseBlock, message_image_refs, message_tool_images,
};
pub use records::{
    AgentEnvelope, BlobMetadata, CompactionSourceRef, Event, ExecutionReport, LLMCallRecord, Run,
    RunState, Session, SkillManifest, SubagentDef, SubagentResult, SubagentTask, Todo, ToolCall,
    ToolCallRecord, ToolDefinition, ToolParameterSchema, ToolPrecondition, ToolResult,
};
pub use timestamp::{Timestamp, TimestampError};

pub use crate::contracts::attempt_ledger::{AttemptLedger, DeliverableDeclaration};

use crate::constants::MAX_DATA_NESTING_DEPTH;
/// The image caps of a tool result live with the other memory caps, in
/// `crate::constants`; they are named here too because the contract models
/// check them.
pub use crate::constants::{MAX_INLINE_TOOL_IMAGE_BYTES, MAX_TOOL_RESULT_IMAGES};

/// A contract model: read from JSON as Pydantic's lax mode reads it, then
/// checked as the reference's validators check it.
pub trait ContractModel: Serialize + DeserializeOwned {
    /// The checks Pydantic runs after the types: field validators, bounds,
    /// caps and model validators, nested models included.
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }

    /// `Model.model_validate(value)` for a JSON value.
    fn from_json(value: Value) -> Result<Self, String> {
        let model: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        model.validate()?;
        Ok(model)
    }

    /// `Model.model_validate_json(text)`.
    fn from_json_str(text: &str) -> Result<Self, String> {
        let model: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        model.validate()?;
        Ok(model)
    }

    /// `model.model_dump(mode="json")`.
    fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Declares a `StrEnum` of the reference: the Rust variants, their string
/// values in declaration order, `as_str`, `ALL`, `FromStr` and serde as the
/// string.
macro_rules! str_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum $name {
            $($(#[$vmeta])* #[serde(rename = $value)] $variant),+
        }

        impl $name {
            /// Every member, in the order the reference declares them.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The member's value.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $value),+
                }
            }
        }

        impl std::str::FromStr for $name {
            type Err = String;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($value => Ok($name::$variant),)+
                    _ => Err(format!("{:?} is not a valid {}", value, stringify!($name))),
                }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}
pub(crate) use str_enum;

str_enum!(
    /// Anthropic-aligned message roles.
    MessageRole { System = "system", User = "user", Assistant = "assistant", Tool = "tool" }
);

str_enum!(
    /// Who put a message into history, as far as a host that keeps history cares.
    MessageOrigin {
        Conversation = "conversation",
        Compaction = "compaction",
        Nudge = "nudge",
        WindDown = "wind_down",
        Recovery = "recovery",
        BackgroundWake = "background_wake",
    }
);

str_enum!(
    /// Why a turn terminated. Drives loop policy.
    StopReason {
        EndTurn = "end_turn",
        ToolUse = "tool_use",
        MaxTokens = "max_tokens",
        MaxTurns = "max_turns",
        StopSequence = "stop_sequence",
        Error = "error",
        Cancelled = "cancelled",
    }
);

str_enum!(
    /// Persistent run state. Mirrors the hosts' `runs.status` column.
    RunStatus {
        Queued = "queued",
        Running = "running",
        Completed = "completed",
        Partial = "partial",
        Error = "error",
        Cancelled = "cancelled",
        Incomplete = "incomplete",
        Paused = "paused",
    }
);

str_enum!(
    /// Every coordinate a run passes through - the one lifecycle list.
    HookEvent {
        RunStart = "run_start",
        RunFinalize = "run_finalize",
        SessionStart = "session_start",
        SessionEnd = "session_end",
        TurnStart = "turn_start",
        TurnEnd = "turn_end",
        ContextTransform = "context_transform",
        RequestPrepare = "request_prepare",
        ResponseReceived = "response_received",
        RequestError = "request_error",
        UserPromptSubmit = "user_prompt_submit",
        PreToolUse = "pre_tool_use",
        ToolExecute = "tool_execute",
        PostToolUse = "post_tool_use",
        FileChanged = "file_changed",
        PreCompact = "pre_compact",
        CompactionCommit = "compaction_commit",
        CompactionRollback = "compaction_rollback",
        PostCompact = "post_compact",
        SubagentStart = "subagent_start",
        SubagentStop = "subagent_stop",
    }
);

str_enum!(
    /// Content block kinds.
    ContentBlockKind {
        Text = "text",
        ToolUse = "tool_use",
        ToolResult = "tool_result",
        Thinking = "thinking",
        ImageRef = "image_ref",
    }
);

str_enum!(
    /// Where one content block belongs in a reader's prose stream.
    BlockVisibility { Public = "public", Collapsed = "collapsed", Hidden = "hidden", Debug = "debug" }
);

str_enum!(
    /// The state of one todo item.
    TodoStatus { Pending = "pending", InProgress = "in_progress", Completed = "completed", Blocked = "blocked" }
);

str_enum!(
    /// What an [`AgentEnvelope`] carries.
    EnvelopeKind { Task = "task", Control = "control", Result = "result", Error = "error" }
);

pub const TERMINAL_TOOL_METADATA_KEY: &str = "protocore.terminal_tool";
pub const TERMINAL_REFUSAL_NEEDS_WORK_METADATA_KEY: &str = "protocore.terminal_refusal_needs_work";
pub const TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY: &str = "protocore.count_as_tool_error";
pub const TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY: &str =
    "protocore.consecutive_error_cap_eligible";
pub const PENDING_READS_METADATA_KEY: &str = "protocore.pending_reads";
pub const TERMINAL_TOOL_STATUS_METADATA_KEY: &str = "protocore.terminal_status";
pub const TERMINAL_TOOL_STATUS_COMPLETED: &str = "completed";
pub const PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY: &str = "protocore.partial_assistant_attempt";
pub const SYNTHETIC_RECOVERY_METADATA_KEY: &str = "protocore.synthetic_recovery";
pub const SYNTHETIC_RECOVERY_SOFT_STOP: &str = "soft_stop";
pub const SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE: &str = "post_tool_empty_nudge";
pub const SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE: &str = "tool_call_truncation_recovery";
pub const SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE: &str = "max_output_token_recovery";
pub const SYNTHETIC_RECOVERY_THINKING_CONTINUE: &str = "thinking_continue_prompt";
pub const SYNTHETIC_RECOVERY_REASONING_CUT: &str = "reasoning_length_cut_nudge";
pub const SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY: &str = "pre_terminal_self_verify";
pub const SYNTHETIC_RECOVERY_LONGFILE_CONTINUE: &str = "longfile_continue";
pub const SYNTHETIC_RECOVERY_TERMINAL_REPAIR: &str = "terminal_candidate_repair";
pub const SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR: &str = "finalize_prose_gate_repair";
pub const SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY: &str = "pre_dispatch_terminal_verify";
pub const SYNTHETIC_RECOVERY_CIRCUIT_BREAKER: &str = "tool_error_circuit_breaker";
pub const SYNTHETIC_RECOVERY_BACKGROUND_WAKE: &str = "background_tasks_finished";
pub const SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL: &str = "guaranteed_terminal_scaffold";
pub const SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE: &str = "terminal_tool_nudge";
pub const SYNTHETIC_RECOVERY_LONGFILE_SALVAGE: &str = "longfile_truncation_salvage";
pub const SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL: &str = "longfile_terminal_seal";
pub const OPERATOR_WORDS_METADATA_KEY: &str = "protocore.operator_words";
pub const IMAGE_REFS_METADATA_KEY: &str = "protocore.image_refs";
pub const TOOL_IMAGES_ELIDED_METADATA_KEY: &str = "protocore.tool_images_elided";
pub const QUEUED_ITEMS_METADATA_KEY: &str = "protocore.queued_items";
pub const ORIGIN_METADATA_KEY: &str = "protocore.origin";
pub const COMPACTION_SUMMARY_METADATA_KEY: &str = "protocore.compaction_summary";
pub const COMPACTION_LEDGER_METADATA_KEY: &str = "protocore.compaction_ledger";
pub const COMPACTION_REFERENCE_METADATA_KEY: &str = "protocore.compaction_reference";
pub const SESSION_HISTORY_SEED_METADATA_KEY: &str = "protocore.session_history_seed";

/// The origin each known recovery kind stands for (`_ORIGIN_BY_RECOVERY_KIND`).
pub const ORIGIN_BY_RECOVERY_KIND: &[(&str, MessageOrigin)] = &[
    (SYNTHETIC_RECOVERY_SOFT_STOP, MessageOrigin::WindDown),
    (
        SYNTHETIC_RECOVERY_BACKGROUND_WAKE,
        MessageOrigin::BackgroundWake,
    ),
    (
        SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
        MessageOrigin::Nudge,
    ),
    (SYNTHETIC_RECOVERY_THINKING_CONTINUE, MessageOrigin::Nudge),
    (SYNTHETIC_RECOVERY_REASONING_CUT, MessageOrigin::Nudge),
    (
        SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY,
        MessageOrigin::Nudge,
    ),
    (SYNTHETIC_RECOVERY_LONGFILE_CONTINUE, MessageOrigin::Nudge),
    (SYNTHETIC_RECOVERY_TERMINAL_REPAIR, MessageOrigin::Nudge),
    (SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR, MessageOrigin::Nudge),
    (
        SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
        MessageOrigin::Nudge,
    ),
    (SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE, MessageOrigin::Nudge),
    (
        SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE,
        MessageOrigin::Recovery,
    ),
    (
        SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
        MessageOrigin::Recovery,
    ),
    (SYNTHETIC_RECOVERY_CIRCUIT_BREAKER, MessageOrigin::Recovery),
    (
        SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
        MessageOrigin::Recovery,
    ),
    (SYNTHETIC_RECOVERY_LONGFILE_SALVAGE, MessageOrigin::Recovery),
    (
        SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL,
        MessageOrigin::Recovery,
    ),
];

/// Python's truthiness of a JSON value.
pub fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The origin a [`SYNTHETIC_RECOVERY_METADATA_KEY`] value stands for: none
/// for a falsy value, the known kind's for a string, `recovery` otherwise.
pub fn synthetic_recovery_origin(kind: Option<&Value>) -> MessageOrigin {
    let Some(kind) = kind.filter(|value| is_truthy(value)) else {
        return MessageOrigin::Conversation;
    };
    match kind {
        Value::String(text) => ORIGIN_BY_RECOVERY_KIND
            .iter()
            .find(|(name, _)| *name == text)
            .map_or(MessageOrigin::Recovery, |(_, origin)| *origin),
        _ => MessageOrigin::Recovery,
    }
}

/// `_cap_tool_images(value, field=...)`: the refusal of a field holding
/// `count` images, past [`MAX_TOOL_RESULT_IMAGES`].
pub fn cap_tool_image_count(count: usize, field: &str) -> Result<(), String> {
    if count > MAX_TOOL_RESULT_IMAGES {
        return Err(format!(
            "{field} carries more than {MAX_TOOL_RESULT_IMAGES} images"
        ));
    }
    Ok(())
}

/// Reject runaway nesting inside a metadata or payload mapping
/// (`_reject_non_finite_floats`). A JSON value cannot hold a non-finite
/// float, so of the reference's two checks only the depth one remains: a
/// container nested [`MAX_DATA_NESTING_DEPTH`] levels below the field is refused.
pub fn reject_runaway_nesting(
    value: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<(), String> {
    let mut stack: Vec<(&Value, String, usize)> = value
        .iter()
        .map(|(key, child)| (child, format!("{field}.{key}"), 1))
        .collect();
    while let Some((item, path, depth)) = stack.pop() {
        let children: Vec<(&Value, String)> = match item {
            Value::Object(map) => map
                .iter()
                .map(|(key, child)| (child, format!("{path}.{key}")))
                .collect(),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, child)| (child, format!("{path}[{index}]")))
                .collect(),
            _ => continue,
        };
        if depth >= MAX_DATA_NESTING_DEPTH {
            return Err(format!(
                "{field} is nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {path}; a structure \
                 this deep is not a value this field carries and walking it would exhaust the interpreter stack"
            ));
        }
        stack.extend(
            children
                .into_iter()
                .map(|(child, child_path)| (child, child_path, depth + 1)),
        );
    }
    Ok(())
}

/// A fresh `str(uuid.uuid4())`.
pub fn new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}
