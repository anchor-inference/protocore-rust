// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-process typed pub/sub: the event taxonomy and the subscription table.
//!
//! This is the sibling-handler signal inside one pod, not the durable
//! cross-pod stream. `IEventStream` is the one that survives a reconnect and
//! replays; this one exists so subsystems in the same process can tell each
//! other something happened without knowing about each other.
//!
//! The fan-out itself stays out of this crate: a handler belongs to whatever
//! is hosting the loop, and awaiting one is that host's business. What lives
//! here is the taxonomy and the table — which handlers are registered for
//! which name, in the order they were registered.
//!
//! Behind the pin: this is still the translation of protocore/events.py at
//! 2.0.0a3 (`c326b1a`), and its tests check that version. The leaves area
//! brings it up to `export/UPSTREAM` (see `legacy-a3/INVENTORY.md`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Typed event taxonomy.
///
/// Deliberately smaller than it could be: a name earns its place by having a
/// subscriber, and names tied to subsystems that no longer exist were dropped
/// rather than kept for symmetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventName {
    // Lifecycle
    SessionStart,
    SessionEnd,
    RunCreated,
    RunStarted,
    RunCompleted,
    RunFailed,
    RunCancelled,
    TurnStart,
    TurnEnd,

    // LLM
    LlmCallStart,
    LlmCallEnd,
    LlmCallFailed,
    LlmContextExceeded,

    // Streaming (Anthropic-aligned)
    MessageStart,
    MessageStop,
    ContentBlockStart,
    ContentBlockDelta,
    ContentBlockStop,
    ToolUseStart,
    ToolUseInputDelta,
    ToolUseStop,

    // Tools
    ToolCallStart,
    ToolCallEnd,
    ToolCallFailed,
    ToolCallPending,
    ToolPermissionDecided,
    ToolDispatchStart,
    ToolDispatchEnd,
    ToolResultEmitted,

    // Tool surface
    ToolSurfaceResolved,
    ToolRetrievalInvoked,
    ToolProgressiveDiscovery,

    // Compaction
    CompactionRoutineStart,
    CompactionRoutineEnd,
    CompactionAutoStart,
    CompactionAutoEnd,
    CompactionEmergencyStart,
    CompactionEmergencyEnd,
    CompactionSnapshotPersisted,
    CompactionRecallArtifact,

    // Hooks
    HookFired,
    HookDenied,
    HookFailed,
    HookModified,

    // Sandbox
    SandboxStarting,
    SandboxReady,
    SandboxFailed,
    SandboxTeardown,

    // Subagent
    SubagentSpawn,
    SubagentComplete,
    SubagentFailed,

    // Skills
    SkillLoaded,
    SkillLoadFailed,
    SkillIndexEmitted,

    // Workspace
    FileChanged,
    WorkspacePolicyDecision,
    WorkspaceApprovalRequested,
    WorkspaceApprovalResolved,

    // Collapse / safety
    CollapseDetected,
    SafetyPolicyDenied,

    // Persistence
    BlobPut,
    RunPersisted,
    SessionPersisted,

    // Token / budget
    // This is an event name, not a credential.
    TokenBudgetExceeded,
    IterationBudgetExceeded,

    // GC
    GcStarted,
    GcCompleted,
    GcFailed,

    // Audit
    AuditEmit,

    // Error
    Error,
    Warning,
}

impl EventName {
    /// Every event name, in declaration order.
    pub const ALL: [Self; 71] = [
        Self::SessionStart,
        Self::SessionEnd,
        Self::RunCreated,
        Self::RunStarted,
        Self::RunCompleted,
        Self::RunFailed,
        Self::RunCancelled,
        Self::TurnStart,
        Self::TurnEnd,
        Self::LlmCallStart,
        Self::LlmCallEnd,
        Self::LlmCallFailed,
        Self::LlmContextExceeded,
        Self::MessageStart,
        Self::MessageStop,
        Self::ContentBlockStart,
        Self::ContentBlockDelta,
        Self::ContentBlockStop,
        Self::ToolUseStart,
        Self::ToolUseInputDelta,
        Self::ToolUseStop,
        Self::ToolCallStart,
        Self::ToolCallEnd,
        Self::ToolCallFailed,
        Self::ToolCallPending,
        Self::ToolPermissionDecided,
        Self::ToolDispatchStart,
        Self::ToolDispatchEnd,
        Self::ToolResultEmitted,
        Self::ToolSurfaceResolved,
        Self::ToolRetrievalInvoked,
        Self::ToolProgressiveDiscovery,
        Self::CompactionRoutineStart,
        Self::CompactionRoutineEnd,
        Self::CompactionAutoStart,
        Self::CompactionAutoEnd,
        Self::CompactionEmergencyStart,
        Self::CompactionEmergencyEnd,
        Self::CompactionSnapshotPersisted,
        Self::CompactionRecallArtifact,
        Self::HookFired,
        Self::HookDenied,
        Self::HookFailed,
        Self::HookModified,
        Self::SandboxStarting,
        Self::SandboxReady,
        Self::SandboxFailed,
        Self::SandboxTeardown,
        Self::SubagentSpawn,
        Self::SubagentComplete,
        Self::SubagentFailed,
        Self::SkillLoaded,
        Self::SkillLoadFailed,
        Self::SkillIndexEmitted,
        Self::FileChanged,
        Self::WorkspacePolicyDecision,
        Self::WorkspaceApprovalRequested,
        Self::WorkspaceApprovalResolved,
        Self::CollapseDetected,
        Self::SafetyPolicyDenied,
        Self::BlobPut,
        Self::RunPersisted,
        Self::SessionPersisted,
        Self::TokenBudgetExceeded,
        Self::IterationBudgetExceeded,
        Self::GcStarted,
        Self::GcCompleted,
        Self::GcFailed,
        Self::AuditEmit,
        Self::Error,
        Self::Warning,
    ];

    /// Wire value, which upstream also uses as the member name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::SessionEnd => "session_end",
            Self::RunCreated => "run_created",
            Self::RunStarted => "run_started",
            Self::RunCompleted => "run_completed",
            Self::RunFailed => "run_failed",
            Self::RunCancelled => "run_cancelled",
            Self::TurnStart => "turn_start",
            Self::TurnEnd => "turn_end",
            Self::LlmCallStart => "llm_call_start",
            Self::LlmCallEnd => "llm_call_end",
            Self::LlmCallFailed => "llm_call_failed",
            Self::LlmContextExceeded => "llm_context_exceeded",
            Self::MessageStart => "message_start",
            Self::MessageStop => "message_stop",
            Self::ContentBlockStart => "content_block_start",
            Self::ContentBlockDelta => "content_block_delta",
            Self::ContentBlockStop => "content_block_stop",
            Self::ToolUseStart => "tool_use_start",
            Self::ToolUseInputDelta => "tool_use_input_delta",
            Self::ToolUseStop => "tool_use_stop",
            Self::ToolCallStart => "tool_call_start",
            Self::ToolCallEnd => "tool_call_end",
            Self::ToolCallFailed => "tool_call_failed",
            Self::ToolCallPending => "tool_call_pending",
            Self::ToolPermissionDecided => "tool_permission_decided",
            Self::ToolDispatchStart => "tool_dispatch_start",
            Self::ToolDispatchEnd => "tool_dispatch_end",
            Self::ToolResultEmitted => "tool_result_emitted",
            Self::ToolSurfaceResolved => "tool_surface_resolved",
            Self::ToolRetrievalInvoked => "tool_retrieval_invoked",
            Self::ToolProgressiveDiscovery => "tool_progressive_discovery",
            Self::CompactionRoutineStart => "compaction_routine_start",
            Self::CompactionRoutineEnd => "compaction_routine_end",
            Self::CompactionAutoStart => "compaction_auto_start",
            Self::CompactionAutoEnd => "compaction_auto_end",
            Self::CompactionEmergencyStart => "compaction_emergency_start",
            Self::CompactionEmergencyEnd => "compaction_emergency_end",
            Self::CompactionSnapshotPersisted => "compaction_snapshot_persisted",
            Self::CompactionRecallArtifact => "compaction_recall_artifact",
            Self::HookFired => "hook_fired",
            Self::HookDenied => "hook_denied",
            Self::HookFailed => "hook_failed",
            Self::HookModified => "hook_modified",
            Self::SandboxStarting => "sandbox_starting",
            Self::SandboxReady => "sandbox_ready",
            Self::SandboxFailed => "sandbox_failed",
            Self::SandboxTeardown => "sandbox_teardown",
            Self::SubagentSpawn => "subagent_spawn",
            Self::SubagentComplete => "subagent_complete",
            Self::SubagentFailed => "subagent_failed",
            Self::SkillLoaded => "skill_loaded",
            Self::SkillLoadFailed => "skill_load_failed",
            Self::SkillIndexEmitted => "skill_index_emitted",
            Self::FileChanged => "file_changed",
            Self::WorkspacePolicyDecision => "workspace_policy_decision",
            Self::WorkspaceApprovalRequested => "workspace_approval_requested",
            Self::WorkspaceApprovalResolved => "workspace_approval_resolved",
            Self::CollapseDetected => "collapse_detected",
            Self::SafetyPolicyDenied => "safety_policy_denied",
            Self::BlobPut => "blob_put",
            Self::RunPersisted => "run_persisted",
            Self::SessionPersisted => "session_persisted",
            Self::TokenBudgetExceeded => "token_budget_exceeded",
            Self::IterationBudgetExceeded => "iteration_budget_exceeded",
            Self::GcStarted => "gc_started",
            Self::GcCompleted => "gc_completed",
            Self::GcFailed => "gc_failed",
            Self::AuditEmit => "audit_emit",
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }

    /// Resolve a wire value.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|n| n.as_str() == value)
    }
}

/// Handlers registered per event name, in registration order.
///
/// Generic over the handler so the crate never has to name what a handler is:
/// a host binds it to whatever it can call. Registration order is the
/// fan-out order, so a subscriber added first is notified first.
#[derive(Debug, Clone, Default)]
pub struct Subscriptions<H> {
    subs: HashMap<String, Vec<H>>,
}

impl<H> Subscriptions<H> {
    pub fn new() -> Self {
        Self {
            subs: HashMap::new(),
        }
    }

    /// Register a handler for one event name.
    pub fn subscribe(&mut self, name: &str, handler: H) {
        self.subs.entry(name.to_string()).or_default().push(handler);
    }

    /// Remove the first handler the predicate accepts. Reports whether one went.
    pub fn unsubscribe<F>(&mut self, name: &str, matches: F) -> bool
    where
        F: FnMut(&H) -> bool,
    {
        let Some(handlers) = self.subs.get_mut(name) else {
            return false;
        };
        match handlers.iter().position(matches) {
            Some(index) => {
                handlers.remove(index);
                true
            }
            None => false,
        }
    }

    /// Handlers registered for one event name, in registration order.
    pub fn handlers(&self, name: &str) -> &[H] {
        self.subs.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// How many handlers are registered for one event name.
    pub fn subscriber_count(&self, name: &str) -> usize {
        self.subs.get(name).map_or(0, Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_round_trips_through_its_wire_value() {
        for name in EventName::ALL {
            assert_eq!(EventName::parse(name.as_str()), Some(name));
        }
        assert_eq!(EventName::ALL.len(), 71);
        assert_eq!(EventName::parse("ev_ensemble_consensus_reached"), None);
    }

    #[test]
    fn the_taxonomy_covers_every_category() {
        for wire in [
            "session_start",
            "session_end",
            "run_started",
            "message_start",
            "content_block_delta",
            "compaction_routine_start",
            "compaction_emergency_start",
            "sandbox_starting",
            "subagent_spawn",
            "hook_fired",
            "gc_started",
            "audit_emit",
        ] {
            assert!(EventName::parse(wire).is_some(), "missing {wire}");
        }
    }

    #[test]
    fn handlers_fan_out_in_registration_order() {
        let mut subs: Subscriptions<&str> = Subscriptions::new();
        subs.subscribe("turn_start", "first");
        subs.subscribe("turn_start", "second");
        assert_eq!(subs.handlers("turn_start"), ["first", "second"]);
        assert_eq!(subs.subscriber_count("turn_start"), 2);
        assert_eq!(subs.subscriber_count("turn_end"), 0);
        assert!(subs.handlers("turn_end").is_empty());
    }

    #[test]
    fn unsubscribing_removes_one_handler_and_reports_it() {
        let mut subs: Subscriptions<&str> = Subscriptions::new();
        subs.subscribe("session_start", "handler");
        assert!(subs.unsubscribe("session_start", |h| *h == "handler"));
        assert_eq!(subs.subscriber_count("session_start"), 0);
        assert!(!subs.unsubscribe("session_start", |h| *h == "handler"));
        assert!(!subs.unsubscribe("never_registered", |h| *h == "handler"));
    }
}
