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
    MessageRole {
        /// The system prompt.
        System = "system",
        /// The user, or the loop speaking for the run.
        User = "user",
        /// The model.
        Assistant = "assistant",
        /// A tool's result.
        Tool = "tool",
    }
);

str_enum!(
    /// Who put a message into history, as far as a host that keeps history cares.
    MessageOrigin {
        /// Written by the caller, the model or a tool: part of the conversation.
        Conversation = "conversation",
        /// A record compaction wrote in place of earlier turns. Not the user's message; it stands
        /// for turns the host already has in their original form.
        Compaction = "compaction",
        /// A correction the loop wrote to steer the model's next step: continue after a
        /// thinking-only or empty answer, call the terminal tool, write the answer as prose first,
        /// verify before finishing. Scaffolding; nobody said it.
        Nudge = "nudge",
        /// The notice that the run is being wound down and its tools are gone. Lives only while the
        /// run drives; the loop removes it when the run settles.
        WindDown = "wind_down",
        /// Scaffolding the loop wrote to recover from a failure of the model's output: a resume
        /// after an output cap or a cut tool call, the corrective turn of the repeated-tool-error
        /// breaker, a synthesised tool call that salvages or seals a long file. Also any recovery
        /// marker the core does not know by name.
        Recovery = "recovery",
        /// The note that background tasks finished, written for the model so it reads their
        /// outcome. Not a caller's turn.
        BackgroundWake = "background_wake",
    }
);

str_enum!(
    /// Why a turn terminated. Drives loop policy.
    StopReason {
        /// The model finished its answer.
        EndTurn = "end_turn",
        /// The model stopped to call tools.
        ToolUse = "tool_use",
        /// The output limit cut the model off.
        MaxTokens = "max_tokens",
        /// The run reached its turn cap.
        MaxTurns = "max_turns",
        /// The model produced a stop sequence.
        StopSequence = "stop_sequence",
        /// The turn failed.
        Error = "error",
        /// The turn was cancelled.
        Cancelled = "cancelled",
    }
);

str_enum!(
    /// Persistent run state. Mirrors the hosts' `runs.status` column.
    RunStatus {
        /// Waiting to start.
        Queued = "queued",
        /// Running.
        Running = "running",
        /// Finished normally.
        Completed = "completed",
        /// Finished with part of its work done.
        Partial = "partial",
        /// Failed.
        Error = "error",
        /// Cancelled.
        Cancelled = "cancelled",
        /// Stopped at a bound before its work was done.
        Incomplete = "incomplete",
        /// Waiting for a person (an approval, an answer).
        Paused = "paused",
    }
);

str_enum!(
    /// Every coordinate a run passes through - the one lifecycle list.
    HookEvent {
        /// A run starts.
        RunStart = "run_start",
        /// A run is about to end.
        RunFinalize = "run_finalize",
        /// A session starts.
        SessionStart = "session_start",
        /// A session ends.
        SessionEnd = "session_end",
        /// A turn starts.
        TurnStart = "turn_start",
        /// A turn ends.
        TurnEnd = "turn_end",
        /// The context of a request may be changed.
        ContextTransform = "context_transform",
        /// A model request is about to be sent.
        RequestPrepare = "request_prepare",
        /// A model response arrived.
        ResponseReceived = "response_received",
        /// A model request failed.
        RequestError = "request_error",
        /// A user message is submitted.
        UserPromptSubmit = "user_prompt_submit",
        /// A tool call is about to be dispatched.
        PreToolUse = "pre_tool_use",
        /// A tool call runs.
        ToolExecute = "tool_execute",
        /// A tool call returned.
        PostToolUse = "post_tool_use",
        /// A tool changed a file.
        FileChanged = "file_changed",
        /// A compaction pass is about to run.
        PreCompact = "pre_compact",
        /// A compaction pass is about to replace the history.
        CompactionCommit = "compaction_commit",
        /// A compaction pass was rolled back.
        CompactionRollback = "compaction_rollback",
        /// A compaction pass ended.
        PostCompact = "post_compact",
        /// A subagent run starts.
        SubagentStart = "subagent_start",
        /// A subagent run ended.
        SubagentStop = "subagent_stop",
    }
);

str_enum!(
    /// Content block kinds.
    ContentBlockKind {
        /// Text.
        Text = "text",
        /// A tool call.
        ToolUse = "tool_use",
        /// A tool result.
        ToolResult = "tool_result",
        /// Reasoning.
        Thinking = "thinking",
        /// A stored image.
        ImageRef = "image_ref",
    }
);

str_enum!(
    /// Where one content block belongs in a reader's prose stream.
    BlockVisibility {
        /// Shown to the reader.
        Public = "public",
        /// Shown folded.
        Collapsed = "collapsed",
        /// Not shown.
        Hidden = "hidden",
        /// Shown only in a debug view.
        Debug = "debug",
    }
);

str_enum!(
    /// The state of one todo item.
    TodoStatus {
        /// Not started.
        Pending = "pending",
        /// Being worked on.
        InProgress = "in_progress",
        /// Done.
        Completed = "completed",
        /// Cannot go on until something else happens.
        Blocked = "blocked",
    }
);

str_enum!(
    /// What an [`AgentEnvelope`] carries.
    EnvelopeKind {
        /// A task for the receiving agent.
        Task = "task",
        /// A control message (stop, pause, ...).
        Control = "control",
        /// A task's result.
        Result = "result",
        /// A task's failure.
        Error = "error",
    }
);

/// ToolResult metadata flag that marks a successful tool as loop-terminal.
pub const TERMINAL_TOOL_METADATA_KEY: &str = "protocore.terminal_tool";
/// ToolResult metadata flag (bool) on an ERROR result of the run's terminal tool.
pub const TERMINAL_REFUSAL_NEEDS_WORK_METADATA_KEY: &str = "protocore.terminal_refusal_needs_work";
/// ToolResult metadata flag (bool) gating the per-run `tool_errors_count`.
pub const TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY: &str = "protocore.count_as_tool_error";
/// ToolResult metadata flag (bool) gating the generic consecutive-error cap.
pub const TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY: &str =
    "protocore.consecutive_error_cap_eligible";
/// ToolResult metadata field (list of paths) the CALLER must open before it continues.
pub const PENDING_READS_METADATA_KEY: &str = "protocore.pending_reads";
/// Optional ToolResult metadata field describing the terminal outcome.
pub const TERMINAL_TOOL_STATUS_METADATA_KEY: &str = "protocore.terminal_status";
/// Terminal-tool status value for a completed external workflow.
pub const TERMINAL_TOOL_STATUS_COMPLETED: &str = "completed";
/// `Message.metadata` flag for an incomplete assistant stream attempt.
pub const PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY: &str = "protocore.partial_assistant_attempt";
/// `Message.metadata` flag marking a turn as runtime-created recovery scaffolding (NOT genuine
/// model output).
pub const SYNTHETIC_RECOVERY_METADATA_KEY: &str = "protocore.synthetic_recovery";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value on the wind-down notification.
pub const SYNTHETIC_RECOVERY_SOFT_STOP: &str = "soft_stop";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the post-tool empty nudge.
pub const SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE: &str = "post_tool_empty_nudge";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for truncation recovery user nudges.
pub const SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE: &str = "tool_call_truncation_recovery";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for max-output resume user nudges.
pub const SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE: &str = "max_output_token_recovery";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for thinking-only continue nudges.
pub const SYNTHETIC_RECOVERY_THINKING_CONTINUE: &str = "thinking_continue_prompt";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for a reasoning length-cut nudge.
pub const SYNTHETIC_RECOVERY_REASONING_CUT: &str = "reasoning_length_cut_nudge";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for pre-terminal self-verify nudges.
pub const SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY: &str = "pre_terminal_self_verify";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for long-file continue nudges.
pub const SYNTHETIC_RECOVERY_LONGFILE_CONTINUE: &str = "longfile_continue";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for terminal-candidate repair nudges.
pub const SYNTHETIC_RECOVERY_TERMINAL_REPAIR: &str = "terminal_candidate_repair";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the prose-gate repair nudge — injected when a run is
/// about to latch a BACKGROUND terminal tool result without any substantive visible assistant
/// prose. The bounded user turn asks the model to emit the final answer as normal text first, then
/// call the terminal tool. It is runtime scaffolding (not user-authored), so it must be filtered
/// from the durable transcript like the other synthetic user nudges.
pub const SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR: &str = "finalize_prose_gate_repair";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for pre-dispatch terminal verification.
pub const SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY: &str = "pre_dispatch_terminal_verify";
/// The marker value of the note the tool-error circuit breaker injects.
pub const SYNTHETIC_RECOVERY_CIRCUIT_BREAKER: &str = "tool_error_circuit_breaker";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the repeated-tool-error circuit-breaker corrective
/// turn — injected ONCE when a tool crosses `LoopConstants.max_consecutive_tool_errors` consecutive
/// failures of the same error class and is hard-stopped for the rest of the run. The bounded user
/// turn tells the model the tool has been disabled and to answer/finalize from the conversation
/// instead of retrying. Runtime scaffolding (not user-authored), so it is filtered from the durable
/// transcript like the other synthetic user nudges.
pub const SYNTHETIC_RECOVERY_BACKGROUND_WAKE: &str = "background_tasks_finished";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the note that closes a request
/// whose history ends on a reply a dropped stream cut short. It exists in that
/// request only, never in the history: a request that ends on an assistant
/// message is a prefill to some providers, which refuse it, and a second
/// assistant turn to a chat template.
pub const SYNTHETIC_RECOVERY_PARTIAL_REPLY_RESUME: &str = "partial_reply_resume";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for guaranteed-terminal scaffold.
pub const SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL: &str = "guaranteed_terminal_scaffold";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the terminal-tool repair nudge.
pub const SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE: &str = "terminal_tool_nudge";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the large-file truncation salvage — the runtime
/// synthesises a clean assistant `tool_use` for the recovered partial `content` so the bytes land
/// on disk and the convergence driver can engage. NOT the model's own words → excluded from
/// durable-answer scans.
pub const SYNTHETIC_RECOVERY_LONGFILE_SALVAGE: &str = "longfile_truncation_salvage";
/// `SYNTHETIC_RECOVERY_METADATA_KEY` value for the run-end terminal seal — when a run is about to
/// complete VOLUNTARILY while a truncation-gated large file is complete-enough but UNSEALED, the
/// runtime synthesises a clean assistant `FinalizeFile` `tool_use` for the active path and
/// dispatches it BEFORE the run completes (deterministic seal; NO LLM call, NO extra turn). NOT the
/// model's own words → excluded from durable-answer scans.
pub const SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL: &str = "longfile_terminal_seal";
/// Who wrote a message, as a host knows and the core cannot tell.
pub const OPERATOR_WORDS_METADATA_KEY: &str = "protocore.operator_words";
/// `Message.metadata` key: the images a user-role message carries.
pub const IMAGE_REFS_METADATA_KEY: &str = "protocore.image_refs";
/// `ToolResultBlock.metadata` key on a result whose images the request left out.
pub const TOOL_IMAGES_ELIDED_METADATA_KEY: &str = "protocore.tool_images_elided";
/// `Message.metadata` key on a message the core placed from queued items.
pub const QUEUED_ITEMS_METADATA_KEY: &str = "protocore.queued_items";
/// `Message.metadata` key naming a message's `MessageOrigin` outright.
pub const ORIGIN_METADATA_KEY: &str = "protocore.origin";
/// `Message.metadata` flag marking a turn as a Tier-2 compaction summary.
pub const COMPACTION_SUMMARY_METADATA_KEY: &str = "protocore.compaction_summary";
/// `Message.metadata` key on the compaction ledger: the ledger's structured state (a dict), from
/// which the ledger is rebuilt and merged on the next pass. Like `COMPACTION_SUMMARY_METADATA_KEY`
/// it makes the message's `Message.origin` `MessageOrigin.compaction`.
pub const COMPACTION_LEDGER_METADATA_KEY: &str = "protocore.compaction_ledger";
/// `Message.metadata` flag (bool) marking a non-tool message as a FROZEN reference block — e.g. the
/// executor's `<environment_context>` / `<memory-context>` bootstrap. When set, Tier-1 may compact
/// the block to a blobbed placeholder once it ages past the recent window AND exceeds the
/// truncation threshold, the same way it sheds large tool results. The original task user turn is
/// NOT tagged, so it is never shed by this path.
pub const COMPACTION_REFERENCE_METADATA_KEY: &str = "protocore.compaction_reference";
/// `Message.metadata` flag (bool) marking a message as a PRIOR-RUN turn that the host executor
/// seeded into a NEW run's engine history (cross-run history seeding). Set `True` on every message
/// the executor rehydrates from the durable `session_messages` projection of earlier runs in the
/// same session, BEFORE the new task's user turn.
pub const SESSION_HISTORY_SEED_METADATA_KEY: &str = "protocore.session_history_seed";

/// `Message.metadata` mark on each text-only assistant message a session seed carries: `true` on an
/// answer, `false` on narration. An answer is an assistant message with text and no tool calls that
/// no tool call or result follows before the next user message. A routine compaction pass reads
/// the mark to choose which answers to leave as they were said.
pub const SESSION_SEED_ANSWER_METADATA_KEY: &str = "protocore.session_seed_answer";

/// `Message.metadata` entry on a message of a seed's newest, unmasked turns:
/// the masked form the next seed would carry for that message, as
/// `{"drop": bool, "message": <Message dumped in JSON mode, without metadata
/// and timestamp> | None}` (`drop` when the masked turn leaves the message
/// out, which it does for a message that is only reasoning).
///
/// In-run compaction reads it before anything else
/// (`runtime::context::compaction::remask_seeded_turns`): the seeded previous
/// turn is carried uncut so the follow-up can read it, and when the run's own
/// work needs room, that turn gives way first, to exactly the bytes the next
/// seed will carry it in.
pub const SESSION_SEED_MASKED_FORM_METADATA_KEY: &str = "protocore.session_seed_masked_form";

/// `ToolResultBlock.metadata` entry (`true`) on a tool output a session seed carried in masked: the
/// block's content is the seed's own wording. The compaction ledger reads a mask in an operator's
/// reply only where this flag is set, and in other seeded output wherever the flag is not `false`.
/// A result of this run's own is never read for a mask.
pub const SESSION_SEED_MASK_METADATA_KEY: &str = "protocore.session_seed_mask";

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
        SYNTHETIC_RECOVERY_PARTIAL_REPLY_RESUME,
        MessageOrigin::Recovery,
    ),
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
    // The walk keeps no path: a mapping is nearly always nowhere near the
    // limit, and the path the refusal names is made by the walk below only
    // for the one that is.
    let mut deep = false;
    let mut shallow: Vec<(&Value, usize)> = value.values().map(|child| (child, 1)).collect();
    while let Some((item, depth)) = shallow.pop() {
        match item {
            Value::Object(map) => {
                if depth >= MAX_DATA_NESTING_DEPTH {
                    deep = true;
                    break;
                }
                shallow.extend(map.values().map(|child| (child, depth + 1)));
            }
            Value::Array(items) => {
                if depth >= MAX_DATA_NESTING_DEPTH {
                    deep = true;
                    break;
                }
                shallow.extend(items.iter().map(|child| (child, depth + 1)));
            }
            _ => {}
        }
    }
    if !deep {
        return Ok(());
    }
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
