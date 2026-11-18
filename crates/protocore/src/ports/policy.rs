// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Policies and observers the turn consults: turn policies and the turn
//! state they see (`contracts/turn_policy.py`), the loop strategy
//! (`runtime/loop_strategies.py`), resilience classification, cache and
//! manifest observers, reasoning effort and turn context providers.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::contract::{
    ContextBundle, EffortRequest, LoopState, Message, PendingInterrupt, RequestManifest,
    ResilienceErrorClass, SharedLoopConstants, TokenUsage, TurnContext, TurnContextRequest,
    TurnCoordinate, TurnEvent,
};
use super::drive::{CallCx, PortStream};
use super::engine_view::{EngineView, HistorySnapshot};
use super::{PortError, PortFuture};

/// `ITurnPolicy` (`contracts/turn_policy.py:306`).
///
/// `name` and `coordinates` are read once, when the turn assembles its set
/// of policies at its start — never under a lock and never again in the
/// turn.
pub trait TurnPolicy: Send + Sync {
    /// `name` (`:310`) — sync property.
    fn name(&self, cx: &CallCx) -> Result<String, PortError>;
    /// `coordinates -> frozenset[TurnCoordinate]` (`:314`) — sync property.
    fn coordinates(&self, cx: &CallCx) -> Result<Vec<TurnCoordinate>, PortError>;
    /// `def apply(turn) -> AsyncIterator[TurnEvent]` (`:317`): a sync call
    /// that returns the async iterator.
    fn apply(
        &self,
        cx: &CallCx,
        turn: TurnContext,
    ) -> Result<Box<dyn PortStream<TurnEvent>>, PortError>;
}

/// `ITurnState` (`contracts/turn_policy.py:110`): the engine as a turn
/// policy sees it. Every member but `persist_snapshot` is sync.
pub trait TurnState: Send + Sync {
    /// `history` (`:121`), read: the engine's list, shared, not copied.
    fn history(&self, cx: &CallCx) -> Result<HistorySnapshot, PortError>;
    /// `history = …`: the list becomes the engine's as it is.
    fn set_history(&self, cx: &CallCx, history: HistorySnapshot) -> Result<(), PortError>;
    /// `history.append(message)` (`runtime/query.py`, `loop_strategies.py`):
    /// the engine's list with `message` after it, in amortized constant time.
    fn append_history(&self, cx: &CallCx, message: Message) -> Result<(), PortError> {
        let mut history = self.history(cx)?;
        history.push(message);
        self.set_history(cx, history)
    }
    /// `state` (`:123`).
    fn state(&self, cx: &CallCx) -> Result<LoopState, PortError>;
    /// `state = …`.
    fn set_state(&self, cx: &CallCx, state: LoopState) -> Result<(), PortError>;
    /// `compaction_backoff_left` (`:125`).
    fn compaction_backoff_left(&self, cx: &CallCx) -> Result<i64, PortError>;
    /// `compaction_backoff_left = …`.
    fn set_compaction_backoff_left(&self, cx: &CallCx, value: i64) -> Result<(), PortError>;
    /// `compaction_backoff_prompt_tokens` (`:128`).
    fn compaction_backoff_prompt_tokens(&self, cx: &CallCx) -> Result<i64, PortError>;
    /// `compaction_backoff_prompt_tokens = …`.
    fn set_compaction_backoff_prompt_tokens(
        &self,
        cx: &CallCx,
        value: i64,
    ) -> Result<(), PortError>;
    /// `rc` (`:131`).
    fn rc(&self, cx: &CallCx) -> Result<SharedLoopConstants, PortError>;
    /// `stop_requested` (`:135`).
    fn stop_requested(&self, cx: &CallCx) -> Result<bool, PortError>;
    /// `is_terminal` (`:139`).
    fn is_terminal(&self, cx: &CallCx) -> Result<bool, PortError>;
    /// `total_usage` (`:143`).
    fn total_usage(&self, cx: &CallCx) -> Result<TokenUsage, PortError>;
    /// `transition_to(new_state)` (`:146`).
    fn transition_to(&self, cx: &CallCx, new_state: LoopState) -> Result<(), PortError>;
    /// `turn_id()` (`:149`).
    fn turn_id(&self, cx: &CallCx) -> Result<String, PortError>;
    /// `prompt_text(name, /, **context)` (`:152`).
    fn prompt_text(
        &self,
        cx: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError>;
    /// `async def persist_snapshot()` (`:155`).
    fn persist_snapshot<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()>;
    /// `mark_pending_approval(tool_call_id, *, tool_name="", payload=None)`
    /// (`:158`).
    fn mark_pending_approval(
        &self,
        cx: &CallCx,
        tool_call_id: &str,
        tool_name: &str,
        payload: Option<Map<String, Value>>,
    ) -> Result<PendingInterrupt, PortError>;
    /// `needs_compaction()` (`:167`).
    fn needs_compaction(&self, cx: &CallCx) -> Result<bool, PortError>;
    /// `needs_emergency_compaction()` (`:170`).
    fn needs_emergency_compaction(&self, cx: &CallCx) -> Result<bool, PortError>;
    /// `forget_tool_name(tool_call_id)` (`:173`).
    fn forget_tool_name(&self, cx: &CallCx, tool_call_id: &str) -> Result<(), PortError>;
    /// `release_interrupt(interrupt_id)` (`:176`).
    fn release_interrupt(&self, cx: &CallCx, interrupt_id: &str) -> Result<(), PortError>;
}

/// `AgentLoop` (`runtime/loop_strategies.py:186`).
pub trait AgentLoop: Send + Sync {
    /// `def prepare_turn(engine, context) -> AsyncIterator[TurnEvent]`
    /// (`:197`): pre-action events; what it changes it changes on the engine.
    fn prepare_turn(
        &self,
        cx: &CallCx,
        engine: &dyn EngineView,
        context: ContextBundle,
    ) -> Result<Box<dyn PortStream<TurnEvent>>, PortError>;
}

/// `IResilienceClassifier` (`contracts/resilience.py:208`).
pub trait ResilienceClassifier: Send + Sync {
    /// `classify_error_text(message, *, tool_name=None) ->
    /// ResilienceErrorClass | None` (`:223`) — sync.
    fn classify_error_text(
        &self,
        cx: &CallCx,
        message: &str,
        tool_name: Option<&str>,
    ) -> Result<Option<ResilienceErrorClass>, PortError>;
}

/// `CacheObserverProtocol` (`contracts/observability.py:43`).
pub trait CacheObserver: Send + Sync {
    /// `record_run_cache_hit_rate(*, tenant_id, cache_read_tokens,
    /// prompt_tokens, cache_breakpoint_count)` (`:55`) — sync.
    fn record_run_cache_hit_rate(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        cache_read_tokens: i64,
        prompt_tokens: i64,
        cache_breakpoint_count: i64,
    ) -> Result<(), PortError>;
}

/// `IRequestManifestSink` (`contracts/observability.py:455`).
pub trait RequestManifestSink: Send + Sync {
    /// `async def record_request_manifest(*, manifest, manifest_id, bodies)`
    /// (`:471`).
    fn record_request_manifest<'a>(
        &'a self,
        cx: &CallCx,
        manifest: RequestManifest,
        manifest_id: &str,
        bodies: BTreeMap<String, Vec<u8>>,
    ) -> PortFuture<'a, ()>;
}

/// `IReasoningEffortClassifier` (`contracts/reasoning_effort.py:48`).
pub trait ReasoningEffortClassifier: Send + Sync {
    /// `async def choose_effort(request) -> str | None` (`:58`).
    fn choose_effort<'a>(
        &'a self,
        cx: &CallCx,
        request: EffortRequest,
    ) -> PortFuture<'a, Option<String>>;
}

/// `ITurnContextProvider` (`contracts/turn_context.py:54`).
pub trait TurnContextProvider: Send + Sync {
    /// `async def turn_context(request) -> str | None` (`:64`).
    fn turn_context<'a>(
        &'a self,
        cx: &CallCx,
        request: TurnContextRequest,
    ) -> PortFuture<'a, Option<String>>;
}
