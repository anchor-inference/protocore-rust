// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! In-process typed pub/sub: the event taxonomy, the subscription table and
//! the bus.
//!
//! Translation of protocore/events.py @ 5e0f073. This is the sibling-handler
//! signal inside one process, not the durable cross-pod stream
//! (`IEventStream`, which survives a reconnect and replays).
//!
//! [`EventBus`] is generic over its handler so a host binds a handler to
//! whatever it can call; the table is a native lock taken only to read or
//! write the list, never while a handler runs. A bus of native handlers
//! ([`EventHandler`]) publishes here; a binding that hosts handlers of its
//! own reads the snapshot ([`EventBus::handlers`]) and calls them itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::exec::lock::{Level, LevelLock};

/// Payload key on every `tool_transport_*` event: which transport the event
/// is about, in the host's own vocabulary. Core neither supplies nor reads
/// the value; it states the key so every host spells it the same way.
pub const TOOL_TRANSPORT_EVENT_FIELD: &str = "transport";

/// Typed event taxonomy.
///
/// Deliberately smaller than it could be: a name earns its place by having a
/// subscriber, and names tied to subsystems that no longer exist were dropped
/// rather than kept for symmetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EventName {
    // Lifecycle
    /// ----- Lifecycle -----
    SessionStart,
    /// A session ended.
    SessionEnd,
    /// A run was created.
    RunCreated,
    /// A run started.
    RunStarted,
    /// A run completed.
    RunCompleted,
    /// A run failed.
    RunFailed,
    /// A run was cancelled.
    RunCancelled,
    /// A turn started.
    TurnStart,
    /// A turn ended.
    TurnEnd,

    // LLM
    /// ----- LLM -----
    LlmCallStart,
    /// A model call returned.
    LlmCallEnd,
    /// A model call failed.
    LlmCallFailed,
    /// A model call was refused for exceeding the context window.
    LlmContextExceeded,

    // Streaming (Anthropic-aligned)
    /// ----- Streaming (Anthropic-aligned) -----
    MessageStart,
    /// The model's message ended.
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

    // Tools
    /// ----- Tools -----
    ToolCallStart,
    /// A tool call finished.
    ToolCallEnd,
    /// A tool call failed.
    ToolCallFailed,
    /// A tool call waits for approval.
    ToolCallPending,
    /// The permission gate decided on a tool call.
    ToolPermissionDecided,
    /// A tool call was dispatched.
    ToolDispatchStart,
    /// A dispatched tool call returned.
    ToolDispatchEnd,
    /// A tool result was put into the transcript.
    ToolResultEmitted,

    // Tool surface
    /// ----- Tool surface -----
    ToolSurfaceResolved,
    /// Tool retrieval ranked the deferred tools for a query.
    ToolRetrievalInvoked,
    /// Deferred tools were loaded onto the surface.
    ToolProgressiveDiscovery,

    // Compaction
    /// ----- Compaction -----
    CompactionRoutineStart,
    /// A routine compaction pass ended.
    CompactionRoutineEnd,
    /// An automatic compaction pass started.
    CompactionAutoStart,
    /// An automatic compaction pass ended.
    CompactionAutoEnd,
    /// An emergency compaction pass started.
    CompactionEmergencyStart,
    /// An emergency compaction pass ended.
    CompactionEmergencyEnd,
    /// The snapshot after a compaction was persisted.
    CompactionSnapshotPersisted,
    /// A compacted result was recalled from its stored artifact.
    CompactionRecallArtifact,

    // Hooks
    /// ----- Hooks -----
    HookFired,
    /// A hook refused the action.
    HookDenied,
    /// A hook failed.
    HookFailed,
    /// A hook changed the action.
    HookModified,

    // Tool transport: whatever a host puts between a tool call and the place
    // it runs. The payload names which one under [`TOOL_TRANSPORT_EVENT_FIELD`].
    /// ----- Tool transport ----- The lifecycle of whatever a host puts between a tool call and the
    /// place it runs — a pool of machines, a container, a remote executor. Core names none of them:
    /// the payload says which one this is, under :data:`TOOL_TRANSPORT_EVENT_FIELD`.
    ToolTransportStarting,
    /// A tool transport is ready.
    ToolTransportReady,
    /// A tool transport failed.
    ToolTransportFailed,
    /// A tool transport is being torn down.
    ToolTransportTeardown,

    // Subagent
    /// ----- Subagent -----
    SubagentSpawn,
    /// A subagent run completed.
    SubagentComplete,
    /// A subagent run failed.
    SubagentFailed,

    // Skills
    /// ----- Skills -----
    SkillLoaded,
    /// A skill could not be loaded.
    SkillLoadFailed,
    /// The skill catalogue was put into the prompt.
    SkillIndexEmitted,

    // Workspace
    /// ----- Workspace -----
    FileChanged,
    /// The workspace policy decided on an action.
    WorkspacePolicyDecision,
    /// A workspace action was sent for approval.
    WorkspaceApprovalRequested,
    /// A workspace approval was decided.
    WorkspaceApprovalResolved,

    // Collapse / safety
    /// ----- Collapse / safety -----
    CollapseDetected,
    /// A safety policy refused an action.
    SafetyPolicyDenied,

    // Persistence
    /// ----- Persistence -----
    BlobPut,
    /// A run record was persisted.
    RunPersisted,
    /// A session record was persisted.
    SessionPersisted,

    // Token / budget
    // This is an event name, not a credential.
    /// ----- Token / budget ----- This is an event name, not a credential.
    TokenBudgetExceeded,
    /// A run used up its iteration budget.
    IterationBudgetExceeded,

    // GC
    /// ----- GC -----
    GcStarted,
    /// A garbage-collection pass of stored data completed.
    GcCompleted,
    /// A garbage-collection pass failed.
    GcFailed,

    // Audit
    /// ----- Audit -----
    AuditEmit,

    // Error
    /// ----- Error -----
    Error,
    /// A warning the runtime reports.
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
        Self::ToolTransportStarting,
        Self::ToolTransportReady,
        Self::ToolTransportFailed,
        Self::ToolTransportTeardown,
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
            Self::ToolTransportStarting => "tool_transport_starting",
            Self::ToolTransportReady => "tool_transport_ready",
            Self::ToolTransportFailed => "tool_transport_failed",
            Self::ToolTransportTeardown => "tool_transport_teardown",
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
    /// An empty set of subscriptions.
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

/// The payload a native handler receives.
pub type Payload = serde_json::Map<String, serde_json::Value>;

/// Why a native handler failed. The bus logs it and goes on to the next
/// handler: one handler's failure never stops the fan-out.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct HandlerError(pub String);

/// A handler the crate can call: synchronous work and an awaited future are
/// both a future here.
pub trait EventHandler: Send + Sync {
    /// Handle one published payload.
    fn handle<'a>(&'a self, payload: &'a Payload) -> BoxFuture<'a, Result<(), HandlerError>>;

    /// What the warning about a failed handler calls it.
    fn describe(&self) -> String {
        std::any::type_name::<Self>().to_string()
    }
}

/// One registration: the handler and the id that names it on the table.
#[derive(Debug, Clone)]
struct Registration<H> {
    id: u64,
    handler: H,
}

/// In-process typed pub/sub. A handler is registered per event name; a
/// publish fans out to a snapshot of the list taken when it starts, in
/// registration order, and a handler's failure is isolated.
///
/// The table is keyed by the name's wire value, as the reference's
/// dictionary keyed by `StrEnum` members is.
pub struct EventBus<H> {
    table: LevelLock<Subscriptions<Registration<H>>>,
    next_id: AtomicU64,
}

impl<H> Default for EventBus<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> EventBus<H> {
    /// A bus without subscribers.
    pub fn new() -> Self {
        Self {
            table: LevelLock::new(Level::Cell, Subscriptions::new()),
            next_id: AtomicU64::new(0),
        }
    }

    /// Register a handler.
    pub fn subscribe(&self, name: &str, handler: H) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.table
            .with(|table| table.subscribe(name, Registration { id, handler }));
    }

    /// Remove the registration `id`; whether it was there.
    pub fn remove(&self, name: &str, id: u64) -> bool {
        self.table
            .with(|table| table.unsubscribe(name, |entry| entry.id == id))
    }

    /// Number of handlers registered for `name`.
    pub fn subscriber_count(&self, name: &str) -> usize {
        self.table.with(|table| table.subscriber_count(name))
    }

    /// `f` on every handler of every name, for a caller that may not wait
    /// (a garbage-collector traversal of a binding): `None`, and nothing
    /// done, when the table is held at the moment. The caller holds no
    /// native lock.
    pub fn try_each<E>(&self, mut f: impl FnMut(&H) -> Result<(), E>) -> Option<Result<(), E>> {
        self.table.try_with(|table| {
            table
                .subs
                .values()
                .flatten()
                .try_for_each(|entry| f(&entry.handler))
        })
    }
}

impl<H: Clone> EventBus<H> {
    /// The handlers registered for `name`, in order, as of now.
    pub fn handlers(&self, name: &str) -> Vec<H> {
        self.table.with(|table| {
            table
                .handlers(name)
                .iter()
                .map(|entry| entry.handler.clone())
                .collect()
        })
    }

    /// The registrations of `name` with their ids, as of now.
    pub fn registrations(&self, name: &str) -> Vec<(u64, H)> {
        self.table.with(|table| {
            table
                .handlers(name)
                .iter()
                .map(|entry| (entry.id, entry.handler.clone()))
                .collect()
        })
    }

    /// Remove the first handler `matches` accepts; whether one went. The
    /// predicate runs on a snapshot, outside the table's lock (it may be a
    /// host's comparison), and the registration it picked is removed by id.
    pub fn unsubscribe(&self, name: &str, mut matches: impl FnMut(&H) -> bool) -> bool {
        let found = self
            .registrations(name)
            .into_iter()
            .find(|(_, handler)| matches(handler));
        match found {
            Some((id, _)) => self.remove(name, id),
            None => false,
        }
    }
}

impl EventBus<Arc<dyn EventHandler>> {
    /// Fan `payload` out to every handler of `name`; a handler's error is
    /// logged and isolated.
    pub async fn publish(&self, name: &str, payload: &Payload) {
        for handler in self.handlers(name) {
            if let Err(error) = handler.handle(payload).await {
                tracing::warn!(
                    "event handler raised for {} (handler={}); isolating: {}",
                    name,
                    handler.describe(),
                    error
                );
            }
        }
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
            "tool_transport_starting",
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

    struct Recorder {
        seen: std::sync::mpsc::Sender<String>,
        tag: &'static str,
        fail: bool,
    }

    impl EventHandler for Recorder {
        fn handle<'a>(&'a self, payload: &'a Payload) -> BoxFuture<'a, Result<(), HandlerError>> {
            Box::pin(async move {
                if self.fail {
                    return Err(HandlerError("boom".into()));
                }
                self.seen
                    .send(format!("{}:{}", self.tag, payload["v"]))
                    .expect("the receiver lives");
                Ok(())
            })
        }
    }

    #[test]
    fn a_failing_handler_does_not_stop_the_fan_out() {
        let (seen, got) = std::sync::mpsc::channel();
        let bus: EventBus<Arc<dyn EventHandler>> = EventBus::new();
        for (tag, fail) in [("bad", true), ("a", false), ("b", false)] {
            bus.subscribe(
                EventName::Error.as_str(),
                Arc::new(Recorder {
                    seen: seen.clone(),
                    tag,
                    fail,
                }),
            );
        }
        let mut payload = Payload::new();
        payload.insert("v".into(), 7.into());
        futures::executor::block_on(bus.publish("error", &payload));
        assert_eq!(got.try_iter().collect::<Vec<_>>(), ["a:7", "b:7"]);
        assert_eq!(bus.subscriber_count("error"), 3);
    }

    #[test]
    fn the_bus_removes_the_first_equal_handler_only() {
        let bus: EventBus<&str> = EventBus::new();
        bus.subscribe("session_start", "h");
        bus.subscribe("session_start", "h");
        assert!(bus.unsubscribe("session_start", |h| *h == "h"));
        assert_eq!(bus.subscriber_count("session_start"), 1);
        assert!(bus.unsubscribe("session_start", |h| *h == "h"));
        assert!(!bus.unsubscribe("session_start", |h| *h == "h"));
        assert_eq!(TOOL_TRANSPORT_EVENT_FIELD, "transport");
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
