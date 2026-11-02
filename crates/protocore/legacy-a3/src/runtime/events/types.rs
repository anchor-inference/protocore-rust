// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `EventType` — the per-turn streaming event taxonomy.
//!
//! Wire compatible with the Anthropic Messages API streaming events plus the
//! extensions this runtime adds. Each value is the string a client reads on
//! the SSE `event:` line.
//!
//! A block's visibility is stated on every `content_block_start` /
//! `content_block_stop` and a durable text block can carry the same judgement
//! as its own property, so the vocabulary belongs to neither surface and is
//! defined once, in the conversation types. It is re-exported here because
//! the stream event types are where a reader of the wire format looks for it.

use serde::{Deserialize, Serialize};

pub use crate::contracts::types::BlockVisibility;

/// Per-turn streaming event taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventType {
    #[serde(rename = "message_start")]
    MessageStart,
    #[serde(rename = "message_stop")]
    MessageStop,
    #[serde(rename = "content_block_start")]
    ContentBlockStart,
    #[serde(rename = "content_block_delta")]
    ContentBlockDelta,
    #[serde(rename = "content_block_stop")]
    ContentBlockStop,
    #[serde(rename = "tool_use_start")]
    ToolUseStart,
    #[serde(rename = "tool_use_input_delta")]
    ToolUseInputDelta,
    #[serde(rename = "tool_use_stop")]
    ToolUseStop,
    #[serde(rename = "tool_result")]
    ToolResult,
    #[serde(rename = "tool_surface_advertised")]
    ToolSurfaceAdvertised,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "sandbox_starting")]
    SandboxStarting,
    #[serde(rename = "sandbox_ready")]
    SandboxReady,
    #[serde(rename = "subagent_spawn")]
    SubagentSpawn,
    #[serde(rename = "subagent_progress")]
    SubagentProgress,
    #[serde(rename = "subagent_complete")]
    SubagentComplete,
    #[serde(rename = "hook_fired")]
    HookFired,
    #[serde(rename = "tool_call_pending")]
    ToolCallPending,
    #[serde(rename = "state_changed")]
    StateChanged,
    #[serde(rename = "reasoning_step")]
    ReasoningStep,
    #[serde(rename = "run_started")]
    RunStarted,
    #[serde(rename = "heartbeat")]
    Heartbeat,
    #[serde(rename = "compaction_started")]
    CompactionStarted,
    #[serde(rename = "compaction_completed")]
    CompactionCompleted,
    #[serde(rename = "run_settled")]
    RunSettled,
    #[serde(rename = "loop_guard_fired")]
    LoopGuardFired,
    #[serde(rename = "tool_result_evicted")]
    ToolResultEvicted,
    #[serde(rename = "steer_queued")]
    SteerQueued,
    #[serde(rename = "follow_up_queued")]
    FollowUpQueued,
    #[serde(rename = "queue_update")]
    QueueUpdate,
    #[serde(rename = "model_changed")]
    ModelChanged,
    #[serde(rename = "thinking_changed")]
    ThinkingChanged,
    #[serde(rename = "background_task_updated")]
    BackgroundTaskUpdated,
    #[serde(rename = "background_wake")]
    BackgroundWake,
    #[serde(rename = "profile_changed")]
    ProfileChanged,
    #[serde(rename = "compact_checkpoint")]
    CompactCheckpoint,
    #[serde(rename = "rules_activated")]
    RulesActivated,
    #[serde(rename = "path_denied")]
    PathDenied,
    #[serde(rename = "intent_committed")]
    IntentCommitted,
    #[serde(rename = "usage_committed")]
    UsageCommitted,
    #[serde(rename = "session_forked")]
    SessionForked,
    #[serde(rename = "lane_locked")]
    LaneLocked,
    #[serde(rename = "recovery_marked")]
    RecoveryMarked,
    #[serde(rename = "candidate_ready")]
    CandidateReady,
    #[serde(rename = "verification_started")]
    VerificationStarted,
    #[serde(rename = "verification_reported")]
    VerificationReported,
    #[serde(rename = "repair_requested")]
    RepairRequested,
    #[serde(rename = "release_decided")]
    ReleaseDecided,
    #[serde(rename = "candidate_released")]
    CandidateReleased,
}

impl EventType {
    /// Every member, in declaration order.
    pub const ALL: [Self; 49] = [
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
        Self::Error,
        Self::SandboxStarting,
        Self::SandboxReady,
        Self::SubagentSpawn,
        Self::SubagentProgress,
        Self::SubagentComplete,
        Self::HookFired,
        Self::ToolCallPending,
        Self::StateChanged,
        Self::ReasoningStep,
        Self::RunStarted,
        Self::Heartbeat,
        Self::CompactionStarted,
        Self::CompactionCompleted,
        Self::RunSettled,
        Self::LoopGuardFired,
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
        Self::CandidateReady,
        Self::VerificationStarted,
        Self::VerificationReported,
        Self::RepairRequested,
        Self::ReleaseDecided,
        Self::CandidateReleased,
    ];

    /// The value on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MessageStart => "message_start",
            Self::MessageStop => "message_stop",
            Self::ContentBlockStart => "content_block_start",
            Self::ContentBlockDelta => "content_block_delta",
            Self::ContentBlockStop => "content_block_stop",
            Self::ToolUseStart => "tool_use_start",
            Self::ToolUseInputDelta => "tool_use_input_delta",
            Self::ToolUseStop => "tool_use_stop",
            Self::ToolResult => "tool_result",
            Self::ToolSurfaceAdvertised => "tool_surface_advertised",
            Self::Error => "error",
            Self::SandboxStarting => "sandbox_starting",
            Self::SandboxReady => "sandbox_ready",
            Self::SubagentSpawn => "subagent_spawn",
            Self::SubagentProgress => "subagent_progress",
            Self::SubagentComplete => "subagent_complete",
            Self::HookFired => "hook_fired",
            Self::ToolCallPending => "tool_call_pending",
            Self::StateChanged => "state_changed",
            Self::ReasoningStep => "reasoning_step",
            Self::RunStarted => "run_started",
            Self::Heartbeat => "heartbeat",
            Self::CompactionStarted => "compaction_started",
            Self::CompactionCompleted => "compaction_completed",
            Self::RunSettled => "run_settled",
            Self::LoopGuardFired => "loop_guard_fired",
            Self::ToolResultEvicted => "tool_result_evicted",
            Self::SteerQueued => "steer_queued",
            Self::FollowUpQueued => "follow_up_queued",
            Self::QueueUpdate => "queue_update",
            Self::ModelChanged => "model_changed",
            Self::ThinkingChanged => "thinking_changed",
            Self::BackgroundTaskUpdated => "background_task_updated",
            Self::BackgroundWake => "background_wake",
            Self::ProfileChanged => "profile_changed",
            Self::CompactCheckpoint => "compact_checkpoint",
            Self::RulesActivated => "rules_activated",
            Self::PathDenied => "path_denied",
            Self::IntentCommitted => "intent_committed",
            Self::UsageCommitted => "usage_committed",
            Self::SessionForked => "session_forked",
            Self::LaneLocked => "lane_locked",
            Self::RecoveryMarked => "recovery_marked",
            Self::CandidateReady => "candidate_ready",
            Self::VerificationStarted => "verification_started",
            Self::VerificationReported => "verification_reported",
            Self::RepairRequested => "repair_requested",
            Self::ReleaseDecided => "release_decided",
            Self::CandidateReleased => "candidate_released",
        }
    }

    /// The member name the facade exposes.
    pub fn attr_name(self) -> &'static str {
        match self {
            Self::MessageStart => "MESSAGE_START",
            Self::MessageStop => "MESSAGE_STOP",
            Self::ContentBlockStart => "CONTENT_BLOCK_START",
            Self::ContentBlockDelta => "CONTENT_BLOCK_DELTA",
            Self::ContentBlockStop => "CONTENT_BLOCK_STOP",
            Self::ToolUseStart => "TOOL_USE_START",
            Self::ToolUseInputDelta => "TOOL_USE_INPUT_DELTA",
            Self::ToolUseStop => "TOOL_USE_STOP",
            Self::ToolResult => "TOOL_RESULT",
            Self::ToolSurfaceAdvertised => "TOOL_SURFACE_ADVERTISED",
            Self::Error => "ERROR",
            Self::SandboxStarting => "SANDBOX_STARTING",
            Self::SandboxReady => "SANDBOX_READY",
            Self::SubagentSpawn => "SUBAGENT_SPAWN",
            Self::SubagentProgress => "SUBAGENT_PROGRESS",
            Self::SubagentComplete => "SUBAGENT_COMPLETE",
            Self::HookFired => "HOOK_FIRED",
            Self::ToolCallPending => "TOOL_CALL_PENDING",
            Self::StateChanged => "STATE_CHANGED",
            Self::ReasoningStep => "REASONING_STEP",
            Self::RunStarted => "RUN_STARTED",
            Self::Heartbeat => "HEARTBEAT",
            Self::CompactionStarted => "COMPACTION_STARTED",
            Self::CompactionCompleted => "COMPACTION_COMPLETED",
            Self::RunSettled => "RUN_SETTLED",
            Self::LoopGuardFired => "LOOP_GUARD_FIRED",
            Self::ToolResultEvicted => "TOOL_RESULT_EVICTED",
            Self::SteerQueued => "STEER_QUEUED",
            Self::FollowUpQueued => "FOLLOW_UP_QUEUED",
            Self::QueueUpdate => "QUEUE_UPDATE",
            Self::ModelChanged => "MODEL_CHANGED",
            Self::ThinkingChanged => "THINKING_CHANGED",
            Self::BackgroundTaskUpdated => "BACKGROUND_TASK_UPDATED",
            Self::BackgroundWake => "BACKGROUND_WAKE",
            Self::ProfileChanged => "PROFILE_CHANGED",
            Self::CompactCheckpoint => "COMPACT_CHECKPOINT",
            Self::RulesActivated => "RULES_ACTIVATED",
            Self::PathDenied => "PATH_DENIED",
            Self::IntentCommitted => "INTENT_COMMITTED",
            Self::UsageCommitted => "USAGE_COMMITTED",
            Self::SessionForked => "SESSION_FORKED",
            Self::LaneLocked => "LANE_LOCKED",
            Self::RecoveryMarked => "RECOVERY_MARKED",
            Self::CandidateReady => "CANDIDATE_READY",
            Self::VerificationStarted => "VERIFICATION_STARTED",
            Self::VerificationReported => "VERIFICATION_REPORTED",
            Self::RepairRequested => "REPAIR_REQUESTED",
            Self::ReleaseDecided => "RELEASE_DECIDED",
            Self::CandidateReleased => "CANDIDATE_RELEASED",
        }
    }

    /// Resolve a wire value back to its member.
    pub fn parse(value: &str) -> Result<Self, String> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == value)
            .ok_or_else(|| format!("invalid EventType: {value}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_member_round_trips_through_its_wire_value() {
        for kind in EventType::ALL {
            assert_eq!(EventType::parse(kind.as_str()), Ok(kind));
        }
    }

    #[test]
    fn wire_value_is_the_lowercased_member_name() {
        for kind in EventType::ALL {
            assert_eq!(kind.as_str(), kind.attr_name().to_lowercase());
        }
    }
}
