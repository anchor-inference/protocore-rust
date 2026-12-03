// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `EventType` — the taxonomy of per-turn streaming events.
//!
//! Translation of protocore/runtime/events/types.py @ ea08fcd. Wire
//! compatible with Anthropic Messages streaming events plus the core's own
//! extensions; each value is the string an SSE client reads on the `event:`
//! line. `EventName` (`crate::events`) stays the in-process bus vocabulary.
//!
//! As in the pin, `BlockVisibility` (defined with the contracts) and
//! `TOOL_TRANSPORT_EVENT_FIELD` (defined with the bus) are re-exported here,
//! where a reader of the wire format looks for them.

use serde::{Deserialize, Serialize};

pub use crate::contracts::types::BlockVisibility;
pub use crate::events::TOOL_TRANSPORT_EVENT_FIELD;

/// Per-turn streaming event taxonomy, in the pin's declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventType {
    /// ----- Anthropic-aligned (mandatory) -----
    MessageStart,
    /// The assistant message ended (its stop reason, usage and outcome).
    MessageStop,
    /// A content block of the message opened.
    ContentBlockStart,
    /// A content block received more text.
    ContentBlockDelta,
    /// A content block closed.
    ContentBlockStop,
    /// The model opened a tool call.
    ToolUseStart,
    /// The model wrote more of a tool call's arguments.
    ToolUseInputDelta,
    /// The model closed a tool call.
    ToolUseStop,
    /// A tool call's result went into the transcript.
    ToolResult,
    /// The tool surface sent with a request.
    ToolSurfaceAdvertised,
    /// A discovery tool (ToolSearch) loaded tools onto the surface; they are advertised from the
    /// next request on, appended in discovery order.
    ToolDiscovered,
    /// The model called a registered tool the request did not advertise. The policy admitted it, so
    /// it ran; it is loaded for the rest of the run.
    ToolUnadvertisedCall,
    /// Tools of a group were loaded: payload `{group, via, tools}`, `via` one of search,
    /// select, group, direct_call or seed.
    ToolGroupLoaded,
    /// The turn failed.
    Error,
    /// ----- Protocore extensions ----- Whatever the host puts between a tool call and the place it
    /// runs. Its payload names the transport under
    /// :data:`~protocore.events.TOOL_TRANSPORT_EVENT_FIELD`.
    ToolTransportStarting,
    /// A tool transport is ready.
    ToolTransportReady,
    /// A subagent run started.
    SubagentSpawn,
    /// A subagent run reported progress.
    SubagentProgress,
    /// A subagent run ended.
    SubagentComplete,
    /// A hook fired.
    HookFired,
    /// A tool call waits for approval.
    ToolCallPending,
    /// A wait was recorded, typed and with an identity. Carries the interrupt that was just parked
    /// and the whole open set beside it, so a host that renders one card per wait can draw a parked
    /// batch in one pass and quote the ids back when the answers arrive.
    InterruptParked,
    /// The loop's state changed.
    StateChanged,
    /// Deep-mode SGR plan step. Carries the structured ordered plan + the single next tool the
    /// model recorded BEFORE acting. Distinct from native CoT, which continues to flow as
    /// `CONTENT_BLOCK_DELTA` thinking deltas (`ProviderDeltaKind.thinking`).
    ReasoningStep,
    /// ----- Loop lifecycle -----
    RunStarted,
    /// The turn is alive while nothing else is emitted.
    Heartbeat,
    /// A compaction pass started.
    CompactionStarted,
    /// A compaction pass ended.
    CompactionCompleted,
    /// The history was rewritten outside the loop (a compaction between runs, a revert, a clear, an
    /// import) through `QueryEngine.replace_history`: payload `{reason, messages_before,
    /// messages_after, prompt_tokens_before, prompt_tokens_after}`.
    HistoryReplaced,
    /// The run reached its final state.
    RunSettled,
    /// The loop guard caught a repetition.
    LoopGuardFired,
    /// A model message's stream was stopped once its tool calls were past what the admission
    /// runs (`stream_tool_call_cut_enabled`). Payload `{turn_id, kept, room,
    /// max_tool_calls_per_turn, budget_left, refused}`: the calls the message keeps, how many of
    /// them the admission runs, the two limits that room came from (`None` for one that does not
    /// bound it), and how many kept calls are answered as not run. The calls after the cut were
    /// never read and are not counted.
    ToolCallStreamCut,
    /// A tool result was replaced by a reference in the request.
    ToolResultEvicted,
    /// A steer message was queued.
    SteerQueued,
    /// A follow-up message was queued.
    FollowUpQueued,
    /// The queues of steer and follow-up messages changed.
    QueueUpdate,
    /// The run's model changed.
    ModelChanged,
    /// Extended thinking was switched on or off.
    ThinkingChanged,
    /// A background task changed status.
    BackgroundTaskUpdated,
    /// Finished background work woke the run.
    BackgroundWake,
    /// The execution profile changed.
    ProfileChanged,
    /// A compaction checkpoint was taken.
    CompactCheckpoint,
    /// Workspace rules were loaded into the prompt.
    RulesActivated,
    /// A path was refused by the workspace policy.
    PathDenied,
    /// A durable intent record was written before a tool call.
    IntentCommitted,
    /// A usage row was recorded.
    UsageCommitted,
    /// The session was forked.
    SessionForked,
    /// A lane was locked to a holder.
    LaneLocked,
    /// A recovery was recorded for an intent.
    RecoveryMarked,
    /// The settings a model step's request was built with, emitted once per request just before it
    /// is handed to the provider, when `step_settings_event_enabled` is on. Payload: a
    /// `StepSettings`.
    StepSettings,
    /// ----- Candidate verification lifecycle ----- These events describe stage progress only.
    /// Projection of content to a public delivery channel remains the responsibility of the caller.
    CandidateReady,
    /// Verification of a candidate started.
    VerificationStarted,
    /// Verification of a candidate reported.
    VerificationReported,
    /// A repair turn was requested after verification.
    RepairRequested,
    /// The release decision of a candidate was made.
    ReleaseDecided,
    /// One atomic projection of an immutable candidate after a release/warn decision.  It is
    /// distinct from the incremental content-block frames that gated delivery intentionally
    /// withholds.
    CandidateReleased,
}

impl EventType {
    /// Every member, in declaration order.
    pub const ALL: [Self; 56] = [
        Self::MessageStart,
        Self::MessageStop,
        Self::ContentBlockStart,
        Self::ContentBlockDelta,
        Self::ContentBlockStop,
        Self::ToolUseStart,
        Self::ToolUseInputDelta,
        Self::ToolUseStop,
        Self::ToolResult,
        Self::ToolSurfaceAdvertised,
        Self::ToolDiscovered,
        Self::ToolUnadvertisedCall,
        Self::ToolGroupLoaded,
        Self::Error,
        Self::ToolTransportStarting,
        Self::ToolTransportReady,
        Self::SubagentSpawn,
        Self::SubagentProgress,
        Self::SubagentComplete,
        Self::HookFired,
        Self::ToolCallPending,
        Self::InterruptParked,
        Self::StateChanged,
        Self::ReasoningStep,
        Self::RunStarted,
        Self::Heartbeat,
        Self::CompactionStarted,
        Self::CompactionCompleted,
        Self::HistoryReplaced,
        Self::RunSettled,
        Self::LoopGuardFired,
        Self::ToolCallStreamCut,
        Self::ToolResultEvicted,
        Self::SteerQueued,
        Self::FollowUpQueued,
        Self::QueueUpdate,
        Self::ModelChanged,
        Self::ThinkingChanged,
        Self::BackgroundTaskUpdated,
        Self::BackgroundWake,
        Self::ProfileChanged,
        Self::CompactCheckpoint,
        Self::RulesActivated,
        Self::PathDenied,
        Self::IntentCommitted,
        Self::UsageCommitted,
        Self::SessionForked,
        Self::LaneLocked,
        Self::RecoveryMarked,
        Self::StepSettings,
        Self::CandidateReady,
        Self::VerificationStarted,
        Self::VerificationReported,
        Self::RepairRequested,
        Self::ReleaseDecided,
        Self::CandidateReleased,
    ];

    fn spelling(self) -> (&'static str, &'static str) {
        match self {
            Self::MessageStart => ("MESSAGE_START", "message_start"),
            Self::MessageStop => ("MESSAGE_STOP", "message_stop"),
            Self::ContentBlockStart => ("CONTENT_BLOCK_START", "content_block_start"),
            Self::ContentBlockDelta => ("CONTENT_BLOCK_DELTA", "content_block_delta"),
            Self::ContentBlockStop => ("CONTENT_BLOCK_STOP", "content_block_stop"),
            Self::ToolUseStart => ("TOOL_USE_START", "tool_use_start"),
            Self::ToolUseInputDelta => ("TOOL_USE_INPUT_DELTA", "tool_use_input_delta"),
            Self::ToolUseStop => ("TOOL_USE_STOP", "tool_use_stop"),
            Self::ToolResult => ("TOOL_RESULT", "tool_result"),
            Self::ToolSurfaceAdvertised => ("TOOL_SURFACE_ADVERTISED", "tool_surface_advertised"),
            Self::ToolDiscovered => ("TOOL_DISCOVERED", "tool_discovered"),
            Self::ToolUnadvertisedCall => ("TOOL_UNADVERTISED_CALL", "tool_unadvertised_call"),
            Self::ToolGroupLoaded => ("TOOL_GROUP_LOADED", "tool_group_loaded"),
            Self::Error => ("ERROR", "error"),
            Self::ToolTransportStarting => ("TOOL_TRANSPORT_STARTING", "tool_transport_starting"),
            Self::ToolTransportReady => ("TOOL_TRANSPORT_READY", "tool_transport_ready"),
            Self::SubagentSpawn => ("SUBAGENT_SPAWN", "subagent_spawn"),
            Self::SubagentProgress => ("SUBAGENT_PROGRESS", "subagent_progress"),
            Self::SubagentComplete => ("SUBAGENT_COMPLETE", "subagent_complete"),
            Self::HookFired => ("HOOK_FIRED", "hook_fired"),
            Self::ToolCallPending => ("TOOL_CALL_PENDING", "tool_call_pending"),
            Self::InterruptParked => ("INTERRUPT_PARKED", "interrupt_parked"),
            Self::StateChanged => ("STATE_CHANGED", "state_changed"),
            Self::ReasoningStep => ("REASONING_STEP", "reasoning_step"),
            Self::RunStarted => ("RUN_STARTED", "run_started"),
            Self::Heartbeat => ("HEARTBEAT", "heartbeat"),
            Self::CompactionStarted => ("COMPACTION_STARTED", "compaction_started"),
            Self::CompactionCompleted => ("COMPACTION_COMPLETED", "compaction_completed"),
            Self::HistoryReplaced => ("HISTORY_REPLACED", "history_replaced"),
            Self::RunSettled => ("RUN_SETTLED", "run_settled"),
            Self::LoopGuardFired => ("LOOP_GUARD_FIRED", "loop_guard_fired"),
            Self::ToolCallStreamCut => ("TOOL_CALL_STREAM_CUT", "tool_call_stream_cut"),
            Self::ToolResultEvicted => ("TOOL_RESULT_EVICTED", "tool_result_evicted"),
            Self::SteerQueued => ("STEER_QUEUED", "steer_queued"),
            Self::FollowUpQueued => ("FOLLOW_UP_QUEUED", "follow_up_queued"),
            Self::QueueUpdate => ("QUEUE_UPDATE", "queue_update"),
            Self::ModelChanged => ("MODEL_CHANGED", "model_changed"),
            Self::ThinkingChanged => ("THINKING_CHANGED", "thinking_changed"),
            Self::BackgroundTaskUpdated => ("BACKGROUND_TASK_UPDATED", "background_task_updated"),
            Self::BackgroundWake => ("BACKGROUND_WAKE", "background_wake"),
            Self::ProfileChanged => ("PROFILE_CHANGED", "profile_changed"),
            Self::CompactCheckpoint => ("COMPACT_CHECKPOINT", "compact_checkpoint"),
            Self::RulesActivated => ("RULES_ACTIVATED", "rules_activated"),
            Self::PathDenied => ("PATH_DENIED", "path_denied"),
            Self::IntentCommitted => ("INTENT_COMMITTED", "intent_committed"),
            Self::UsageCommitted => ("USAGE_COMMITTED", "usage_committed"),
            Self::SessionForked => ("SESSION_FORKED", "session_forked"),
            Self::LaneLocked => ("LANE_LOCKED", "lane_locked"),
            Self::RecoveryMarked => ("RECOVERY_MARKED", "recovery_marked"),
            Self::StepSettings => ("STEP_SETTINGS", "step_settings"),
            Self::CandidateReady => ("CANDIDATE_READY", "candidate_ready"),
            Self::VerificationStarted => ("VERIFICATION_STARTED", "verification_started"),
            Self::VerificationReported => ("VERIFICATION_REPORTED", "verification_reported"),
            Self::RepairRequested => ("REPAIR_REQUESTED", "repair_requested"),
            Self::ReleaseDecided => ("RELEASE_DECIDED", "release_decided"),
            Self::CandidateReleased => ("CANDIDATE_RELEASED", "candidate_released"),
        }
    }

    /// Wire value.
    pub fn as_str(self) -> &'static str {
        self.spelling().1
    }

    /// Member name of the reference's `StrEnum`.
    pub fn member_name(self) -> &'static str {
        self.spelling().0
    }

    /// Resolve a wire value.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == value)
    }
}

impl std::fmt::Display for EventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_member_round_trips_and_serde_agrees() {
        assert_eq!(EventType::ALL.len(), 56);
        for kind in EventType::ALL {
            assert_eq!(EventType::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::String(kind.as_str().into())
            );
            assert_eq!(kind.member_name().to_ascii_lowercase(), kind.as_str());
        }
        assert_eq!(EventType::parse("sandbox_starting"), None);
        assert_eq!(TOOL_TRANSPORT_EVENT_FIELD, "transport");
    }
}
