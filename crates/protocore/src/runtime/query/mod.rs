// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the frame of a turn.
//!
//! [`drive_run`] is what `QueryEngine.run` does after its admission
//! (`query_engine.py:2092-2109`): the turn-start snapshot, `driving_turn`
//! (`:2112-2151`) around `_query_raw` (`query.py:2336`) around
//! [`drive_turn`] (`_drive_turn`, `query.py:2368-2750`) around
//! [`stream_one_assistant_message`] (`_stream_one_assistant_message`,
//! `query.py:3559-4879`), each event projected through
//! `_project_public_turn_event` (`query_engine.py:2193`) on its way out.
//!
//! The orchestration is the reference's, step by step: the stop check, the
//! turn-start replays, the compaction gate, the prompt hook, the context,
//! the loop of assistant messages with its stream attempts and in-place
//! recoveries, the seams of the turn's policies, the history, the tool
//! round, the finish. Every branch that belongs to another area is a call
//! of a seam in that area's file, named as the reference function it
//! translates: `stream`, `recovery`, `compaction_round` (stream);
//! `dispatch`, `helpers` (dispatch); `terminal` (terminal); `resume`,
//! `background`, `skills` (resume). A seam whose reference is a no-op on
//! the run in front of it answers so; otherwise it raises
//! [`TurnError::Unbuilt`] naming its area, never a different answer.
//! `docs/native/integration.md` lists the seams.
//!
//! Cancellation (§2.4): every await of a port is cancellable on the drive's
//! signal; a cancellation is `TurnError::Cancelled`, which passes through
//! every frame with `?` and runs only the `finally` part of `driving_turn`
//! (the closing snapshot) - no `run_finalize`, no state change, no event.

pub mod background;
pub mod compaction_round;
pub mod dispatch;
pub mod helpers;
pub mod recovery;
pub mod request;
pub mod resume;
pub mod skills;
pub mod strategy;
pub mod stream;
pub mod terminal;

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::contracts::hooks::HookAction;
use crate::contracts::middleware::LifecycleOutcome;
use crate::contracts::turn_policy::{
    TurnCoordinate, TurnDirective, TurnFlags, TurnFlagsCell, TurnPolicyOutcome,
};
use crate::contracts::types::ToolDefinition;
use crate::contracts::types::{
    ContentBlock, Event, HookEvent, Message, MessageRole, StopReason, Timestamp, ToolCall,
    ToolUseBlock,
};
use crate::exec::cancel::cancellable_task;
use crate::exec::lock::{Level, LevelLock};
use crate::ports::drive::{CallCx, Delivery, TurnScope};
use crate::ports::history::HistorySnapshot;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::context::compaction::estimate::estimate_history_tokens_both;
use crate::runtime::correctness_bind::{LifecycleIdentity, fire_lifecycle_through};
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::loop_state::LoopState;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::turn_policies::TurnPolicyRegistry;
use crate::runtime::turn_policies::{effort_classifier, run_settled};

/// An event of the turn, made the way `TurnEvent(type=…, run_id=…,
/// payload=…)` is.
pub fn turn_event(engine: &QueryEngine, kind: EventType, payload: Map<String, Value>) -> TurnEvent {
    TurnEvent::new(kind, engine.config().run_id.clone(), payload)
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `yield event` of `QueryEngine.run`: the event goes through the public
/// delivery boundary (`_project_public_turn_event`) and each projected event
/// to the consumer, lockstep. A drive opened for raw delivery
/// (`_query_raw`, `_stream_one_assistant_message`) hands the event on as it
/// is: the boundary is its consumer's.
pub async fn yield_event(
    engine: &QueryEngine,
    cx: &CallCx,
    event: TurnEvent,
) -> Result<(), TurnError> {
    if cx.delivery() == Delivery::Raw {
        return emit(cx, event).await;
    }
    for projected in project_public_turn_event(engine, Some(cx), event)? {
        emit(cx, projected).await?;
    }
    Ok(())
}

/// One event to the consumer. An exception the consumer threw in at it
/// (`athrow`) is raised here, at the `yield`, as the reference's generator
/// raises it - unless the drive leaves it to the code that opened it
/// ([`CallCx::throw_abandons`]): then the turn ends as a close ends it.
async fn emit(cx: &CallCx, event: TurnEvent) -> Result<(), TurnError> {
    match cx.emit(event).await {
        Ok(()) => Ok(()),
        Err(closed) => {
            if !cx.throw_abandons()
                && let Some(thrown) = cx.scope().take_thrown()
            {
                cx.note_thrown();
                return Err(TurnError::Port(thrown));
            }
            Err(closed.into())
        }
    }
}

/// `_project_public_turn_event` (`query_engine.py:2193-2262`): the terminal
/// `message_stop` is stamped with the run's outcome; a run whose candidate
/// delivery is gated holds its reader envelopes
/// (`dispatch::public_delivery`), any other passes everything.
pub fn project_public_turn_event(
    engine: &QueryEngine,
    cx: Option<&CallCx>,
    event: TurnEvent,
) -> Result<Vec<TurnEvent>, TurnError> {
    let event = if event.kind == EventType::MessageStop {
        stamp_run_outcome(engine, cx, event)?
    } else {
        event
    };
    if engine.config().verification_delivery
        == Some(crate::contracts::evidence::VerificationDelivery::Gated)
    {
        return Ok(dispatch::public_delivery::project_gated(engine, event));
    }
    Ok(vec![event])
}

/// `_stamp_run_outcome` (`query_engine.py:2264-2307`) and `_run_outcome`
/// (`:2309-2331`) for a run with no wind-down (`soft_stop.cause` is `None`
/// until the soft-stop area builds it), the queued input left unplaced
/// (`leftover_queued_ids`) and no recorded cause.
pub fn stamp_run_outcome(
    engine: &QueryEngine,
    cx: Option<&CallCx>,
    mut event: TurnEvent,
) -> Result<TurnEvent, crate::ports::PortError> {
    let stop_reason = event.payload.get("stop_reason").cloned();
    if stop_reason.as_ref().and_then(Value::as_str) == Some(StopReason::ToolUse.as_str()) {
        return Ok(event);
    }
    let reason = stop_reason.as_ref().and_then(Value::as_str);
    let windup_cause = crate::runtime::soft_stop::cause(engine);
    let (outcome, cause) = run_outcome(engine, reason, windup_cause.as_deref());
    // `recoverable_after(outcome, cause, self.recovery_budget, rc)`: the
    // budget is minted here if nothing minted it yet.
    let budget = engine.ensure_recovery_budget(cx)?;
    let recoverable = crate::contracts::recovery::recoverable_after(
        outcome,
        cause.as_ref(),
        &budget,
        &engine.recovery_bounds(),
        Some(engine.clock().time()),
    );
    let payload = &mut event.payload;
    payload.insert(
        "has_final_answer".into(),
        Value::Bool(engine.has_final_answer()),
    );
    payload.insert(
        "refused_tool_calls_count".into(),
        Value::from(engine.refused_tool_calls_count()),
    );
    if let Some(windup) = windup_cause {
        payload.insert("soft_stop_cause".into(), Value::from(windup));
    }
    payload.insert("outcome".into(), Value::from(outcome.as_str()));
    payload.insert(
        "cause".into(),
        cause.map_or(Value::Null, |c| {
            serde_json::to_value(c).unwrap_or(Value::Null)
        }),
    );
    // `leftover_queued_ids(self)`, after a look at a queue the host holds
    // as a list of its own.
    let _ = engine.fresh();
    let leftover = engine.with_state_host(|s| s.live_queues.leftover_ids());
    payload.insert(
        "leftover_queued".into(),
        Value::Array(leftover.into_iter().map(Value::String).collect()),
    );
    payload.insert(
        "recoverable_after".into(),
        recoverable.map_or(Value::Null, Value::from),
    );
    Ok(event)
}

/// `_run_outcome(stop_reason, windup_cause)` (`query_engine.py:2321`): the
/// run's outcome and its typed cause, decided from how its last turn
/// stopped. A stop and a failure outrank the wind-down: a run cancelled or
/// failed while winding down ended that way, not by the bound it was
/// closing on. `stop_reason` is the stop's reason when it is a string (the
/// reference compares it with `==`, so anything else matches no reason).
pub fn run_outcome(
    engine: &QueryEngine,
    stop_reason: Option<&str>,
    windup_cause: Option<&str>,
) -> (
    crate::contracts::outcome::RunOutcome,
    Option<crate::contracts::outcome::RunCause>,
) {
    use crate::contracts::outcome::{RunCause, RunOutcome};
    let state = engine.state();
    if stop_reason == Some(StopReason::Cancelled.as_str()) || state == LoopState::Cancelled {
        (
            RunOutcome::Stopped,
            Some(RunCause::new(StopReason::Cancelled.as_str())),
        )
    } else if stop_reason == Some(StopReason::Error.as_str()) || state == LoopState::Failed {
        let recorded = engine.with_state_host(|s| s.run_cause.clone());
        (
            RunOutcome::Failed,
            Some(recorded.unwrap_or_else(|| RunCause::new(StopReason::Error.as_str()))),
        )
    } else if let Some(windup) = windup_cause {
        let recorded = engine
            .with_state_host(|s| s.run_cause.clone())
            .filter(|c| c.kind == windup);
        (
            crate::runtime::soft_stop::outcome_of(windup),
            Some(recorded.unwrap_or_else(|| RunCause::new(windup))),
        )
    } else {
        (RunOutcome::Completed, None)
    }
}

/// The native `_persist_snapshot` (`query_engine.py:4274-4318`), or the
/// host's replacement of it.
///
/// A snapshot reads the host's object of the run state in first; what the
/// crate wrote into its handle since the last write-back (the streaks, the
/// satisfied preconditions) goes there before, so the read takes nothing
/// back. The reference has one object, read and written in place.
pub async fn persist_snapshot(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    engine.run_state().push_to_host(cx)?;
    if let Some(host) = engine.host()
        && let Some(call) = host.persist_snapshot(cx)
    {
        return Ok(cancellable_task(cx.cancel(), call).await??);
    }
    let Some(source) = engine.seams().snapshot.clone() else {
        return Err(TurnError::unbuilt("resume", "engine.snapshot()"));
    };
    // The history travels shared and is dumped where the event is read.
    let snapshot = source.snapshot_shared(cx, engine)?;
    let config = engine.config();
    let event = Event {
        id: crate::runtime::events::envelope::new_event_id(),
        run_id: config.run_id.clone(),
        name: "state_snapshot".into(),
        payload: engine.snapshot_payload(Value::Null),
        created_at: Timestamp::now_utc(),
    };
    let event = crate::ports::snapshot::SnapshotEvent::new(event, snapshot);
    let events = cx.ports().events.clone();
    Ok(cancellable_task(cx.cancel(), events.emit_snapshot(cx, event)).await??)
}

/// `QueryEngine.run` after its admission, to the end of `driving_turn`.
pub async fn drive_run(engine: QueryEngine, mut cx: CallCx) -> Result<(), TurnError> {
    let id = cx.drive();
    if TurnScope::current() == Some(id) {
        drive_run_scoped(&engine, &mut cx).await
    } else {
        TurnScope::run(id, drive_run_scoped(&engine, &mut cx)).await
    }
}

/// The body of `_query` (`query.py:2249-2289`), the reset already done by
/// [`QueryEngine::drive_prepared`]: `_query_raw` under the drive's scope.
pub async fn drive_prepared(engine: QueryEngine, mut cx: CallCx) -> Result<(), TurnError> {
    let id = cx.drive();
    if TurnScope::current() == Some(id) {
        query_raw(&engine, &mut cx).await
    } else {
        TurnScope::run(id, query_raw(&engine, &mut cx)).await
    }
}

/// `_stream_one_assistant_message(engine, context)` (`query.py:3559`) as a
/// drive of its own: the loop of assistant messages for `context`, under
/// the drive's scope, its events delivered as the call context says.
pub async fn drive_assistant_messages(
    engine: QueryEngine,
    mut cx: CallCx,
    context: RoundContext,
) -> Result<(), TurnError> {
    let id = cx.drive();
    if TurnScope::current() == Some(id) {
        stream_one_assistant_message(&engine, &mut cx, context).await
    } else {
        TurnScope::run(id, stream_one_assistant_message(&engine, &mut cx, context)).await
    }
}

async fn drive_run_scoped(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    // `await self._persist_snapshot()` (`:2092`): before `driving_turn`, so
    // an error here leaves without `run_finalize` and without the closing
    // snapshot, and a `stop()` now only sets the flag.
    persist_snapshot(engine, cx).await?;
    // `driving_turn` (`:2137`).
    let host = engine.host();
    if let Some(host) = &host {
        host.enter_drive(cx)?;
    }
    engine.set_active(cx, true);
    let body = query_raw(engine, cx).await;
    // `finally` (`:2140-2151`).
    engine.set_active(cx, false);
    if let Some(host) = &host {
        host.leave_drive(cx);
    }
    if engine.is_terminal() {
        terminal::soft_stop_leave(engine)?;
    }
    persist_snapshot(engine, cx).await?;
    retire_own_background_work(engine, cx).await?;
    body
}

/// `await asyncio.shield(asyncio.ensure_future(self.retire_own_background_work()))`
/// (`query_engine.py:2149-2151`): the retirement is a task of its own that
/// a cancellation of the drive leaves running - the drive keeps it - while
/// this await ends cancelled.
pub(crate) async fn retire_own_background_work(
    engine: &QueryEngine,
    cx: &CallCx,
) -> Result<(), TurnError> {
    let work = retire_now(engine.clone(), cx.fork());
    match crate::exec::cancel::shield(cx.cancel(), &cx.keeper(), work).await {
        Ok(retired) => retired,
        Err(crate::exec::cancel::Cancelled) => Err(TurnError::Cancelled),
    }
}

/// `retire_own_background_work` (`query_engine.py:2153-2191`): a terminal
/// run with a work scope of its own stops what the pool holds under it.
async fn retire_now(engine: QueryEngine, cx: CallCx) -> Result<(), TurnError> {
    let config = engine.config();
    let scope = config.work_session_id.as_str();
    let pool = cx.ports().background_pool.clone();
    let Some(pool) = pool else {
        return Ok(());
    };
    if scope.is_empty() || scope == config.session_id {
        return Ok(());
    }
    if !engine.is_terminal() {
        return Ok(());
    }
    let grace = engine.rc().child_run_retire_grace_seconds;
    // A pool without `stop_session` is not asked (`:2179-2181`).
    let Err(error) = pool.stop_session_if_any(&cx, scope, grace).await else {
        return Ok(());
    };
    // `except Exception` (`:2184`): a failure to clean up is not a failure
    // of the run that just finished.
    let error = error.swallow_unless_unbuilt()?;
    tracing::warn!(
        target: "protocore.runtime.query_engine",
        exc_info = &error as &(dyn std::error::Error + 'static),
        "DIAG engine.retire_background_failed run={} tenant={} scope={}",
        config.run_id,
        config.tenant_id,
        scope
    );
    Ok(())
}

/// `fire_lifecycle(engine, point, payload)` (`runtime/correctness_bind.py:69`):
/// the registry's dispatch with the run's identity, and the `HOOK_FIRED`
/// event to yield. No live registration: the payload back, no event.
pub(crate) async fn fire_lifecycle(
    engine: &QueryEngine,
    cx: &CallCx,
    point: HookEvent,
    payload: Map<String, Value>,
) -> Result<(LifecycleOutcome, Option<TurnEvent>), TurnError> {
    // `from protocore.runtime.correctness_bind import fire_lifecycle` at
    // every coordinate: a replacement the host made is the one called.
    if let Some(host) = engine.host().filter(|host| host.host_lifecycle()) {
        return Ok(host.host_fire_lifecycle(cx, point, payload).await?);
    }
    fire_lifecycle_native(engine, cx, point, payload).await
}

/// `correctness_bind.fire_lifecycle(engine, point, payload)` itself: the
/// coordinate dispatched to the run's live registrations, whatever the host
/// put in the module's place (what a replacement that delegates calls).
pub async fn fire_lifecycle_native(
    engine: &QueryEngine,
    cx: &CallCx,
    point: HookEvent,
    payload: Map<String, Value>,
) -> Result<(LifecycleOutcome, Option<TurnEvent>), TurnError> {
    let registry = cx.ports().lifecycle_hooks.clone();
    let live = registry.filter(|_| engine.rc().typed_hooks_enabled);
    let Some(registry) = live else {
        return Ok((
            LifecycleOutcome {
                payload,
                ..LifecycleOutcome::default()
            },
            None,
        ));
    };
    let config = engine.config();
    let identity = LifecycleIdentity {
        run_id: config.run_id.clone(),
        session_id: config.session_id.clone(),
        tenant_id: config.tenant_id.clone(),
    };
    Ok(fire_lifecycle_through(cx, registry.as_ref(), &identity, point, &payload).await?)
}

/// `_apply_context_transform(context, payload)` (`query.py:2310`): the two
/// fields a `context_transform` chain may rewrite, each only when it came
/// back as the right shape - a list of strings, a non-empty string. Anything
/// else leaves the context as it was.
fn apply_context_transform(context: &mut RoundContext, payload: &Map<String, Value>) {
    let sections = match payload.get("system_prompt_sections") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => None,
    };
    let language = match payload.get("active_language") {
        Some(Value::String(language)) => Some(language.clone()),
        _ => None,
    };
    let (sections, language) = context_transform_updates(
        &context.system_sections,
        &context.active_language,
        sections,
        language,
    );
    if let Some(sections) = sections {
        context.system_sections = sections;
    }
    if let Some(language) = language {
        context.active_language = language;
    }
}

/// What `_apply_context_transform` changes, given the two fields as a
/// transform returned them in the right shape (`None` otherwise): the
/// sections when they differ, the language when it is not empty and
/// differs.
pub fn context_transform_updates(
    sections_now: &[String],
    language_now: &str,
    sections: Option<Vec<String>>,
    language: Option<String>,
) -> (Option<Vec<String>>, Option<String>) {
    let sections = sections.filter(|s| s.as_slice() != sections_now);
    let language = language.filter(|l| !l.is_empty() && l != language_now);
    (sections, language)
}

/// `_query_raw` (`query.py:2336-2365`): `run_finalize` however the turn
/// ended — except by a cancellation, a close or another `BaseException`,
/// which `except Exception` does not catch.
///
/// An exception the consumer throws in at an event of the turn
/// (`athrow`) is raised by `_query_raw`'s own `yield`, caught by that
/// `except Exception` and the turn it was iterating abandoned: here the turn
/// ends as a close ends it, and the exception is the turn's error.
pub async fn query_raw(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let abandons = cx.throw_abandons();
    cx.set_throw_abandons(true);
    let result = drive_turn(engine, cx).await;
    cx.set_throw_abandons(abandons);
    let thrown = cx.scope().take_thrown();
    // `str(exc)` of what the consumer threw in: its message.
    let thrown_text = thrown.as_ref().map(|t| t.raised().message().to_string());
    let error = match (thrown, result) {
        (Some(thrown), _) if matches!(thrown, crate::ports::PortError::Exception(_)) => {
            Some(TurnError::Port(thrown))
        }
        (Some(thrown), _) => return Err(TurnError::Port(thrown)),
        (None, Ok(())) => None,
        (None, Err(e)) if e.is_exception() => Some(e),
        (None, Err(e)) => return Err(e),
    };
    let mut payload = Map::new();
    payload.insert("run_id".into(), Value::from(engine.config().run_id.clone()));
    payload.insert("state".into(), Value::from(engine.state().as_str()));
    payload.insert(
        "error".into(),
        match (&thrown_text, &error) {
            (Some(text), Some(_)) => Value::from(text.clone()),
            (_, error) => error
                .as_ref()
                .map_or(Value::Null, |e| Value::from(e.to_string())),
        },
    );
    let (_finalize, finalize_evt) =
        fire_lifecycle(engine, cx, HookEvent::RunFinalize, payload).await?;
    if let Some(evt) = finalize_evt {
        yield_event(engine, cx, evt).await?;
    }
    match error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// `_emit_state_change` (`query.py:3165`).
pub fn state_change(
    engine: &QueryEngine,
    from: LoopState,
    to: LoopState,
    reason: &str,
) -> TurnEvent {
    turn_event(
        engine,
        EventType::StateChanged,
        obj(json!({"from": from.as_str(), "to": to.as_str(), "reason": reason})),
    )
}

/// Whether a host error is the wheel's `UnbuiltError`: a part of the
/// facade not translated yet. Never isolated as an ordinary failure of the
/// host, so a stand-in cannot pass for a hook or a store that answered.
pub fn is_unbuilt(error: &crate::ports::PortError) -> bool {
    error.is_instance("protocore._rs.UnbuiltError")
}

/// `_history_has_terminal_tool_result(engine)` (`query.py:7752`) of the
/// engine's history: a successful result the terminal tool flagged, of the
/// expected terminal tool when one is configured - not any tool result.
pub fn has_terminal_tool_result(engine: &QueryEngine) -> bool {
    terminal::history_has_terminal_tool_result(
        &engine.history(),
        engine.config().expected_terminal_tool.as_deref(),
    )
}

/// The engine as `correctness_bind` sees it, inside one drive.
pub struct EngineCorrectness<'a> {
    /// The engine.
    pub engine: &'a QueryEngine,
    /// The call's context.
    pub cx: &'a CallCx,
}

impl crate::runtime::correctness_bind::CorrectnessHost for EngineCorrectness<'_> {
    fn rc(&self) -> Arc<crate::contracts::runtime_constants::LoopConstants> {
        self.engine.rc()
    }
    fn run_id(&self) -> String {
        self.engine.config().run_id.clone()
    }
    fn session_id(&self) -> String {
        self.engine.config().session_id.clone()
    }
    fn tenant_id(&self) -> String {
        self.engine.config().tenant_id.clone()
    }
    fn usage_rows(&self) -> Vec<crate::runtime::usage_ledger::UsageRow> {
        self.engine.with_state_host(|s| s.usage_rows.clone())
    }
    fn set_usage_rows(&self, rows: Vec<crate::runtime::usage_ledger::UsageRow>) {
        // `engine.usage_rows = append_usage(...)`: a new list.
        self.engine.replace_usage_rows(rows);
    }
    /// `writer = getattr(engine, "persist_correctness", None); if
    /// callable(writer): writer(engine)`.
    fn persist_correctness(&self) -> Result<(), crate::ports::PortError> {
        match self.engine.host() {
            Some(host) if host.has_attr("persist_correctness") => {
                host.call_with_engine_sync(self.cx, "persist_correctness")
            }
            _ => Ok(()),
        }
    }
    fn lifecycle_hooks(&self) -> Option<Arc<dyn crate::ports::hooks::LifecycleRegistry>> {
        self.cx.ports().lifecycle_hooks.clone()
    }
    fn push_span(&self, span: crate::runtime::telemetry::Span) {
        self.engine.with_state_host(|s| s.spans.push(span));
    }
}

/// `persist_correctness(engine)` (`correctness_bind.py:16`).
pub fn persist_correctness(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    use crate::runtime::correctness_bind::CorrectnessHost;
    Ok(EngineCorrectness { engine, cx }.persist_correctness()?)
}

/// `commit_usage(engine, kind=..., input_tokens=..., output_tokens=...,
/// success=..., operation_id=...)` (`correctness_bind.py:22`): a row on the
/// engine's usage ledger and its `usage_committed` event, nothing while the
/// ledger is off.
pub(crate) fn commit_usage(
    engine: &QueryEngine,
    cx: &CallCx,
    usage: crate::runtime::correctness_bind::CommitUsage,
) -> Result<Option<TurnEvent>, TurnError> {
    if !engine.rc().usage_ledger_enabled {
        return Ok(None);
    }
    Ok(crate::runtime::correctness_bind::commit_usage(
        &EngineCorrectness { engine, cx },
        usage,
    )?)
}

/// A [`commit_usage`] row with no operation id.
pub(crate) fn usage(
    kind: &str,
    input_tokens: i64,
    output_tokens: i64,
    success: bool,
) -> crate::runtime::correctness_bind::CommitUsage {
    crate::runtime::correctness_bind::CommitUsage {
        kind: kind.to_owned(),
        input_tokens,
        output_tokens,
        success,
        operation_id: None,
    }
}

/// Where `_this_round_messages` (`query.py:7631`) starts: after the last
/// message a caller put in - a user message that is not one of the runtime's
/// nudges (a truthy `SYNTHETIC_RECOVERY_METADATA_KEY`) and not a record of
/// compaction (`MessageOrigin::Compaction`).
pub fn this_round_start<'a>(messages: impl IntoIterator<Item = &'a Message>) -> usize {
    use crate::contracts::types::{MessageOrigin, SYNTHETIC_RECOVERY_METADATA_KEY};
    let mut start = 0;
    for (index, message) in messages.into_iter().enumerate() {
        if message.role == MessageRole::User
            && !crate::runtime::context::compaction::units::truthy(
                message.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY),
            )
            && message.origin() != MessageOrigin::Compaction
        {
            start = index + 1;
        }
    }
    start
}

/// `persist_history(engine)` (`runtime/history_persist.py:309`): nothing to
/// hand over without a session history store; with one, the host's
/// comparison of its own message objects against the marker it keeps
/// ([`crate::runtime::query_engine::EngineHost::persist_history`]).
pub(crate) fn persist_history(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    if let Some(host) = engine.host()
        && (host.has_attr("persist_history_delta") || host.has_attr("persist_session_history"))
    {
        return match host.persist_history(cx) {
            Some(written) => written.map_err(TurnError::from),
            None => Err(TurnError::unbuilt(
                "integration",
                "persist_history(engine) with a session history store attached",
            )),
        };
    }
    Ok(())
}

/// `_hook_denied_stop(engine, point, outcome)` (`query.py:2293`).
pub fn hook_denied_stop(
    engine: &QueryEngine,
    point: HookEvent,
    outcome: &LifecycleOutcome,
) -> TurnEvent {
    turn_event(
        engine,
        EventType::MessageStop,
        obj(json!({
            "stop_reason": "hook_denied",
            "hook": point.as_str(),
            "verdict": outcome.verdict.as_str(),
            "reason": outcome.reason,
            "decided_by": outcome.decided_by,
        })),
    )
}

/// The cancel terminal of a stop: before the start (`query.py:2375-2420`)
/// or after the round left the run neither terminal nor done
/// (`:2708-2740`).
async fn cancel_terminal(
    engine: &QueryEngine,
    cx: &mut CallCx,
    reason: &str,
) -> Result<(), TurnError> {
    let before_start = reason == "stop_before_start";
    if before_start {
        dispatch::replay_recorded_tool_outcomes(engine, cx).await?;
    }
    helpers::synthesize_missing_tool_results(engine)?;
    let restored = resume::restore_queued_items(engine)?;
    resume::persist_live_control(engine, cx).await?;
    if before_start && let Some(evt) = commit_usage(engine, cx, usage("abort", 0, 0, false))? {
        yield_event(engine, cx, evt).await?;
    }
    let from = engine.state();
    let changed = state_change(engine, from, LoopState::Cancelled, reason);
    if before_start {
        // `yield _emit_state_change(...)` first, then `transition_to`.
        yield_event(engine, cx, changed).await?;
        engine.transition_to(LoopState::Cancelled)?;
    } else {
        engine.transition_to(LoopState::Cancelled)?;
        yield_event(engine, cx, changed).await?;
    }
    let stop = turn_event(
        engine,
        EventType::MessageStop,
        obj(json!({
            "turn_id": engine.turn_id(),
            "stop_reason": StopReason::Cancelled.as_str(),
            "restored_queue_text": restored.text,
            "restored_queue_items": restored.items,
        })),
    );
    yield_event(engine, cx, stop).await
}

/// `_drive_turn` (`query.py:2368-2750`).
pub async fn drive_turn(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    // ── 1. Stop check (`:2375-2420`).
    if engine.stop_requested() {
        return cancel_terminal(engine, cx, "stop_before_start").await;
    }
    // PENDING -> RUNNING (`:2423-2429`).
    if engine.state() == LoopState::Pending {
        engine.transition_to(LoopState::Running)?;
        let evt = turn_event(
            engine,
            EventType::StateChanged,
            obj(json!({"from": LoopState::Pending.as_str(), "to": LoopState::Running.as_str()})),
        );
        yield_event(engine, cx, evt).await?;
    }
    // The rung a restore re-seated the run on (`:2434-2439`).
    if let Some(evt) = resume::restored_model_change_event(engine, cx)? {
        yield_event(engine, cx, evt).await?;
    }
    // `:2442-2457`.
    engine.with_state(cx, |s| {
        s.reset_block_idx();
        s.total_usage.reset_turn();
    });
    persist_history(engine, cx)?;
    skills::populate_discovered_rules(engine, cx).await?;
    dispatch::replay_recorded_tool_outcomes(engine, cx).await?;
    dispatch::settle_interrupted_tool_intents(engine, cx).await?;
    dispatch::discard_answered_tool_outcomes(engine, cx).await?;

    // `run_start` (`:2461-2476`).
    let mut start = Map::new();
    start.insert("run_id".into(), Value::from(config.run_id.clone()));
    let (run_start, run_start_evt) = fire_lifecycle(engine, cx, HookEvent::RunStart, start).await?;
    if let Some(evt) = run_start_evt {
        yield_event(engine, cx, evt).await?;
    }
    if !run_start.allowed() {
        let evt = turn_event(
            engine,
            EventType::MessageStop,
            obj(
                json!({"stop_reason": "hook_denied", "hook": HookEvent::RunStart.as_str(), "reason": run_start.reason}),
            ),
        );
        return yield_event(engine, cx, evt).await;
    }

    // The manual checkpoint (`:2478-2519`).
    let latest = engine.latest_user_message();
    if rc.compaction_manual_enabled
        && let Some(message) = latest
            .as_ref()
            .filter(|m| m.text().trim_start().starts_with("/compact"))
    {
        compaction_round::manual_compact_checkpoint(engine, cx, message).await?;
    }

    // ── 2. Compaction check (`:2528-2539`), on one estimate of the history.
    let snapshot = engine.history();
    let mut estimate = engine.estimate_history(&snapshot);
    // A count moved the factor: the gate reads the history in its tokens.
    if compaction_round::calibrate_near_compaction_trigger(engine, cx, &estimate).await? {
        estimate = engine.estimate_history(&snapshot);
    }
    let budgets = derive_budgets(&rc);
    // `engine.needs_emergency_compaction()` / `engine.needs_compaction()`:
    // a seam the host put on the engine is the one the pin's turn calls.
    let emergency = rc.compaction_emergency_proactive_enabled
        && match engine.host_seam_truthy(cx, "needs_emergency_compaction") {
            Some(answer) => answer?,
            None => estimate.calibrated > budgets.compaction_emergency_tokens,
        };
    let routine = !emergency
        && match engine.host_seam_truthy(cx, "needs_compaction") {
            Some(answer) => answer?,
            None => estimate.calibrated > budgets.compaction_trigger_tokens,
        };
    if emergency || routine {
        let reason = if emergency {
            "proactive_emergency"
        } else {
            "routine"
        };
        compaction_round::run_compaction(engine, cx, emergency, reason).await?;
    }

    // ── 3. UserPromptSubmit hook (`:2542-2591`).
    let message = latest.as_ref().map_or(Value::Null, |m| {
        serde_json::to_value(&**m).unwrap_or(Value::Null)
    });
    let payload = obj(json!({
        "run_id": config.run_id,
        "tenant_id": config.tenant_id,
        "message": message,
    }));
    let hook_result = safe_hook_invoke(engine, cx, HookEvent::UserPromptSubmit, payload).await?;
    let denied = hook_result.action == HookAction::Deny;
    let fired = turn_event(
        engine,
        EventType::HookFired,
        obj(json!({
            "hook_event": HookEvent::UserPromptSubmit.as_str(),
            "outcome": if denied { "deny" } else { "success" },
        })),
    );
    yield_event(engine, cx, fired).await?;
    if denied {
        helpers::synthesize_missing_tool_results(engine)?;
        let reason = if hook_result.reason.is_empty() {
            "hook_denied".to_string()
        } else {
            hook_result.reason.clone()
        };
        let from = engine.state();
        engine.transition_to(LoopState::Failed)?;
        yield_event(
            engine,
            cx,
            state_change(engine, from, LoopState::Failed, &reason),
        )
        .await?;
        let message = if hook_result.reason.is_empty() {
            "blocked by policy".to_string()
        } else {
            hook_result.reason.clone()
        };
        let err = turn_event(
            engine,
            EventType::Error,
            obj(json!({"kind": "hook_denied", "message": message})),
        );
        yield_event(engine, cx, err).await?;
        let stop = turn_event(
            engine,
            EventType::MessageStop,
            obj(json!({"turn_id": engine.turn_id(), "stop_reason": StopReason::Error.as_str()})),
        );
        return yield_event(engine, cx, stop).await;
    }

    // `_classify_reasoning_effort` (`:2593-2595`).
    if let Some(chosen) = effort_classifier::classify_reasoning_effort(cx, engine).await? {
        yield_event(engine, cx, chosen).await?;
    }

    // ── 4. Context bundle (`:2601-2642`).
    let tools: Arc<[ToolDefinition]> = Arc::from(build_tool_surface(engine, cx)?);
    let catalogue = skills::run_catalogue_blocks(engine, cx).await?;
    let rule_bodies = skills::rule_bodies_for_prompt(engine)?;
    skills::load_triggered_skill_bodies(engine, cx).await?;
    // `skill_catalog_block` with the active rule bodies after it
    // (`:2608-2618`).
    let skill_index_block = skill_index_block(catalogue, rule_bodies);
    // `_llm_history(engine)` reads the history as it is now (`:2627`): what
    // the compaction above rewrote, not what the gate measured.
    let (current, replaced) = engine.history_kept();
    let (snapshot, estimate) = if current.ptr_eq(&snapshot) {
        (snapshot, estimate)
    } else {
        let estimate = engine.estimate_history(&current);
        (current, estimate)
    };
    let kept = snapshot.clone();
    let mut context = RoundContext::built(
        engine,
        cx,
        snapshot,
        estimate,
        tools.clone(),
        &skill_index_block,
    )?;
    // `:2637-2642`: only the first build of the turn reports what it evicted.
    if !context.evicted.is_empty() {
        let evicted = turn_event(
            engine,
            EventType::ToolResultEvicted,
            obj(json!({"tool_call_ids": context.evicted})),
        );
        yield_event(engine, cx, evicted).await?;
        // The reference's `llm_history` holds the history's own objects: a
        // change the consumer made to one in answer to the event is what
        // the request sends.
        context.take_changes_in_place(engine, &kept, replaced);
    }
    engine.with_state(cx, |s| s.begin_wire_round());
    // ── 4b. The loop strategy's step (`:2667-2682`): Direct contributes
    // nothing; Deep's planning turn, once recorded, is in the history the
    // action stream sees. The rebuild is handed the surface the first build
    // was (`tools=tool_defs`, `:2759-2765`), not what a host's bundle kept of
    // it.
    if config.run_mode == "deep" && strategy::prepare_deep_turn(engine, cx, &context).await? {
        let snapshot = engine.history();
        let estimate = engine.estimate_history(&snapshot);
        context = RoundContext::built(engine, cx, snapshot, estimate, tools, &skill_index_block)?;
    }

    // ── 5-9. The assistant messages of the turn (`:2685-2692`).
    stream_one_assistant_message(engine, cx, context).await?;

    // `:2699-2747`.
    if engine.is_terminal() {
        return maybe_run_settled(engine, cx).await;
    }
    if engine.stop_requested() {
        return cancel_terminal(engine, cx, "stop_requested").await;
    }
    if engine.state() == LoopState::Awaiting {
        return Ok(());
    }
    maybe_run_settled(engine, cx).await
}

/// The context bundle a round is streamed from: what `build_context`
/// (`context_manager.build_context`) puts in a request, as far as the
/// skeleton builds it - the history as it is, and the one estimate of it
/// the round's compaction gate and request size read.
#[derive(Clone)]
pub struct RoundContext {
    /// The history the round sends.
    pub history: Vec<Arc<Message>>,
    /// Its estimate.
    pub estimate: HistoryEstimate,
    /// `context.tools`: the definitions `build_tool_surface` gave, the list
    /// the request advertises.
    pub tools: Arc<[ToolDefinition]>,
    /// `context.budgets.max_context`: what the request's output budget is
    /// sized from (`query.py:5074`) - `derive_budgets` of the manager's rc
    /// for the manager's own bundle (`manager.py:335`), whatever a host's
    /// bundle says for its own.
    pub max_context: i64,
    /// `context.system_prompt_sections`: the config's sections, then the
    /// run's catalogue block, then the loaded skills' - what the request's
    /// system message is made of.
    pub system_sections: Vec<String>,
    /// `context.active_language`: the language of the latest message, or the
    /// one a `context_transform` chain put in its place.
    pub active_language: String,
    /// The call ids `_llm_history` evicted from this view (`:2629`).
    pub evicted: Vec<String>,
}

/// The block `build_context` takes as `skill_index_block` (`query.py:2608-2618`):
/// the run's catalogues, then the active rule bodies, one per line.
fn skill_index_block(catalogue: String, rule_bodies: Vec<String>) -> String {
    if rule_bodies.is_empty() {
        return catalogue;
    }
    let bodies = rule_bodies.join("\n");
    if catalogue.is_empty() {
        bodies
    } else {
        format!("{catalogue}\n{bodies}")
    }
}

impl RoundContext {
    /// `_llm_history(engine)` and `build_context(...)` over `snapshot`,
    /// estimated as `estimate`.
    pub fn built(
        engine: &QueryEngine,
        cx: &CallCx,
        snapshot: HistorySnapshot,
        estimate: HistoryEstimate,
        tools: Arc<[ToolDefinition]>,
        skill_index_block: &str,
    ) -> Result<Self, TurnError> {
        let request::LlmHistory {
            view: history,
            evicted,
        } = request::llm_history(engine, cx, &snapshot)?;
        // A `build_context` the host replaced is what the reference's turn
        // calls (settled when the turn opened): the round is the bundle it
        // returned, estimated as the request it makes is.
        if let Some(host) = engine.host().filter(|host| host.host_build_context()) {
            let call = crate::runtime::query_engine::HostBuildContext {
                history,
                tools,
                skill_index_block: skill_index_block.to_string(),
            };
            let bundle = host.host_build_context_call(cx, call)?;
            return Self::of_host_bundle(engine, bundle, evicted);
        }
        // `build_context(..., skills_loaded=engine._skill_loaded_bundles)`.
        let loaded = skills::skill_loaded_bundles(engine);
        // The bundle's `messages` and `tools` are the lists handed in,
        // which the round keeps itself: only the rest is worked out.
        let manager = engine.context_manager();
        let frame = manager.context_frame(
            history.last().map(|m| m.as_ref()),
            &loaded,
            &engine.config().system_prompt_sections,
            skill_index_block,
        );
        Ok(Self {
            history,
            estimate,
            tools,
            max_context: derive_budgets(&manager.rc()).max_context,
            system_sections: frame.system_prompt_sections,
            active_language: frame.active_language,
            evicted,
        })
    }

    /// The round a host's `build_context` returned `bundle` for: its
    /// messages, tools and sections, and its `budgets.max_context` the
    /// output budget is sized from, as the reference's request reads them.
    fn of_host_bundle(
        engine: &QueryEngine,
        bundle: crate::runtime::query_engine::HostContextBundle,
        evicted: Vec<String>,
    ) -> Result<Self, TurnError> {
        let snapshot: HistorySnapshot = bundle.messages.iter().cloned().collect();
        let estimate = engine.estimate_history(&snapshot);
        Ok(Self {
            history: bundle.messages,
            estimate,
            tools: Arc::from(bundle.tools),
            max_context: bundle.max_context,
            system_sections: bundle.system_prompt_sections,
            active_language: bundle.active_language,
            evicted,
        })
    }

    /// The context of the next message, after a tool round (`:4865-4875`).
    pub async fn next(engine: &QueryEngine, cx: &mut CallCx) -> Result<Self, TurnError> {
        let tools = Arc::from(build_tool_surface(engine, cx)?);
        let (snapshot, replaced) = engine.history_kept();
        let estimate = engine.estimate_history(&snapshot);
        let kept = snapshot.clone();
        let catalogue = skills::run_catalogue_blocks(engine, cx).await?;
        let mut context = Self::built(engine, cx, snapshot, estimate, tools, &catalogue)?;
        // The catalogue's await may run code of the host after the list was
        // read; the reference's list holds the objects that code changes.
        context.take_changes_in_place(engine, &kept, replaced);
        Ok(context)
    }

    /// Put into the request's history the messages the host changed in
    /// place since `kept` was read, each where the old one stands. A
    /// message the view made itself (an evicted or trimmed copy) is left
    /// as it was made, as the reference's copy is.
    pub fn take_changes_in_place(
        &mut self,
        engine: &QueryEngine,
        kept: &HistorySnapshot,
        replaced: u64,
    ) {
        let changed = engine.changed_in_place(kept, replaced);
        if changed.is_empty() {
            return;
        }
        // Keyed by the old allocation, which `kept` holds alive meanwhile.
        let changed: std::collections::HashMap<*const Message, Arc<Message>> = changed
            .into_iter()
            .map(|(old, now)| (Arc::as_ptr(&old), now))
            .collect();
        for message in &mut self.history {
            if let Some(now) = changed.get(&Arc::as_ptr(message)) {
                *message = now.clone();
            }
        }
    }
}

/// `_turn_budget_after(outcome, max_messages, flags)` (`query.py:985`).
fn turn_budget_after(outcome: &TurnPolicyOutcome, max_messages: i64, flags: &TurnFlagsCell) -> i64 {
    budget_after_restart(
        outcome.turn_budget,
        outcome.extra_turn,
        max_messages,
        flags.snapshot().assistant_message_idx,
    )
}

/// [`turn_budget_after`] over the values it reads: the budget a policy set,
/// whether it asked for one more message, the loop's budget and where the
/// loop is.
pub fn budget_after_restart(
    turn_budget: Option<i64>,
    extra_turn: bool,
    max_messages: i64,
    assistant_message_idx: i64,
) -> i64 {
    if let Some(budget) = turn_budget {
        return budget;
    }
    if extra_turn {
        return max_messages.max(assistant_message_idx + 1);
    }
    max_messages
}

/// `_cancel_checkpoint(engine, flags, policies)` (`query.py:1097`): the
/// caller reads `flags.terminal_yielded` afterwards.
pub async fn cancel_checkpoint(
    engine: &QueryEngine,
    cx: &CallCx,
    flags: &TurnFlagsCell,
    policies: &TurnPolicyRegistry,
) -> Result<(), TurnError> {
    let outcome = policies::consult(
        engine,
        cx,
        policies,
        flags,
        TurnCoordinate::CancelCheckpoint,
        |_| {},
    )
    .await?;
    if outcome.directive == TurnDirective::EndTurn {
        flags.with(|f| f.terminal_yielded = true);
    }
    Ok(())
}

/// `cancel_checkpoint=partial(_cancel_checkpoint, engine, flags, policies)`
/// (`query.py:3862`, `:4018`): the checkpoint a policy runs between the side
/// effects of its own (the dispatches of a truncated-call recovery, the
/// salvage of an output-capped round). Each call of the callable is one
/// checkpoint; the policy reads `flags.terminal_yielded` afterwards.
pub fn offered_cancel_checkpoint(
    engine: &QueryEngine,
    flags: &TurnFlagsCell,
    policies: &TurnPolicyRegistry,
) -> crate::contracts::turn_policy::CancelCheckpoint {
    let (engine, flags, policies) = (engine.clone(), flags.clone(), policies.clone());
    Arc::new(move || {
        Ok(Box::new(CheckpointStream {
            engine: engine.clone(),
            flags: flags.clone(),
            policies: policies.clone(),
            done: false,
        })
            as Box<dyn crate::ports::drive::PortStream<TurnEvent>>)
    })
}

/// One `_cancel_checkpoint(...)` generator. Its events go to the drive as
/// every policy event does ([`policies::TurnSink`]), so the stream itself
/// yields nothing: the order the reader sees is the pin's, the checkpoint's
/// events before whatever the policy emits next.
struct CheckpointStream {
    engine: QueryEngine,
    flags: TurnFlagsCell,
    policies: TurnPolicyRegistry,
    done: bool,
}

impl crate::ports::drive::PortStream<TurnEvent> for CheckpointStream {
    fn next<'a>(&'a mut self, cx: &CallCx) -> crate::ports::PortFuture<'a, Option<TurnEvent>> {
        let cx = cx.fork();
        crate::ports::native(async move {
            if !std::mem::replace(&mut self.done, true) {
                cancel_checkpoint(&self.engine, &cx, &self.flags, &self.policies)
                    .await
                    .map_err(crate::ports::PortError::from)?;
            }
            Ok(None)
        })
    }

    fn aclose<'a>(&'a mut self, _cx: &CallCx) -> crate::ports::PortFuture<'a, ()> {
        self.done = true;
        crate::ports::ready(Ok(()))
    }
}

/// `_complete_via_terminal_tool(engine, flags, policies)` (`query.py:1115`)
/// and its `_finish_taken_over`: a finish is not a place a turn can be
/// sent back from.
pub async fn complete_via_terminal_tool(
    engine: &QueryEngine,
    cx: &CallCx,
    flags: &TurnFlagsCell,
    policies: &TurnPolicyRegistry,
) -> Result<(), TurnError> {
    let outcome = policies::consult(
        engine,
        cx,
        policies,
        flags,
        TurnCoordinate::TerminalToolFinish,
        |t| t.terminal_tool_finished = true,
    )
    .await?;
    finish_taken_over(TurnCoordinate::TerminalToolFinish, outcome.directive).map(|_| ())
}

/// `_finish_taken_over(turn)` (`query.py:1022`): whether a finish policy
/// took the completion over (`end_turn`); a `restart_turn` the finish seams
/// cannot honour is refused.
pub fn finish_taken_over(
    coordinate: TurnCoordinate,
    directive: TurnDirective,
) -> Result<bool, TurnError> {
    unsupported_restart(coordinate, directive)?;
    Ok(directive == TurnDirective::EndTurn)
}

/// `UnsupportedTurnDirectiveError(coordinate, directive)` for a
/// `restart_turn` at a seam that cannot honour one.
fn unsupported_restart(
    coordinate: TurnCoordinate,
    directive: TurnDirective,
) -> Result<(), TurnError> {
    if directive != TurnDirective::RestartTurn {
        return Ok(());
    }
    let error =
        crate::runtime::turn_policies::UnsupportedTurnDirectiveError::new(coordinate, directive);
    // The class of `protocore.runtime.turn_policies` (a `ValueError`); the
    // binding raises it from the native reading, which it takes by two
    // arguments, not by the message.
    let raised = crate::ports::Raised::new(
        [
            "protocore.runtime.turn_policies.UnsupportedTurnDirectiveError",
            "builtins.ValueError",
            "builtins.Exception",
        ],
        error.to_string(),
    )
    .with_native(Arc::new(error));
    Err(TurnError::Port(crate::ports::PortError::Exception(raised)))
}

/// Where the loop goes after a consultation that did not proceed.
enum Next {
    /// `return` out of the turn's loop.
    Return,
    /// `continue` the outer loop: the next assistant message.
    NextMessage,
}

/// The common answer of the loop to `end_turn` / `restart_turn` at a seam
/// of the outer loop: `None` to go on.
async fn after_seam(
    engine: &QueryEngine,
    cx: &mut CallCx,
    outcome: &TurnPolicyOutcome,
    context: &mut RoundContext,
) -> Result<Option<Next>, TurnError> {
    match outcome.directive {
        TurnDirective::EndTurn => Ok(Some(Next::Return)),
        TurnDirective::RestartTurn => {
            if outcome.rebuild_context {
                *context = recovery::rebuild_context_for_recovery(engine, cx).await?;
            }
            Ok(Some(Next::NextMessage))
        }
        _ => Ok(None),
    }
}

/// The time a round's tool results were ready (`time.perf_counter()`).
fn ready_now(engine: &QueryEngine) -> f64 {
    engine.timer().now().as_secs_f64()
}

/// `_with_stream_cut(payload, result)`: `payload` marked `stream_cut` when the
/// run stopped reading the message.
///
/// The finish reason stays the provider's when the stream got as far as
/// sending one, so a length finish is still a length finish; a cut made while
/// the model was still writing reads `tool_use`, and this mark is what says
/// the runtime ended it. A message cut because it had only reasoned reads
/// `length` and carries `stream_cut_reason` too, so it is not taken for the
/// output cap. A message read to its end carries no mark at all.
fn with_stream_cut(
    mut payload: Map<String, Value>,
    result: &stream::StreamAttemptResult,
) -> Map<String, Value> {
    if result.stream_cut {
        payload.insert("stream_cut".into(), Value::Bool(true));
        if let Some(reason) = result.stream_cut_reason.as_deref() {
            payload.insert("stream_cut_reason".into(), Value::from(reason));
        }
    }
    payload
}

/// The end of a stream attempt that finished (`query.py:3756-3779`): its
/// usage committed and `response_received` fired, each event yielded.
async fn finish_attempt(
    engine: &QueryEngine,
    cx: &CallCx,
    result: &stream::StreamAttemptResult,
) -> Result<(), TurnError> {
    let (retrying, spent) = engine.with_state_host(|s| {
        (
            s.per_turn.transient_stream_retry_count > 0,
            (
                s.total_usage.this_turn_input,
                s.total_usage.this_turn_output,
            ),
        )
    });
    let kind = if retrying { "retry" } else { "inference" };
    if let Some(evt) = commit_usage(engine, cx, usage(kind, spent.0, spent.1, true))? {
        yield_event(engine, cx, evt).await?;
    }
    let (_received, evt) = fire_lifecycle(
        engine,
        cx,
        HookEvent::ResponseReceived,
        with_stream_cut(
            obj(json!({
                "finish_reason": result.finish_reason,
                "tool_call_count": result.tool_calls.len(),
                "text_length": result.text_buffer.chars().count(),
            })),
            result,
        ),
    )
    .await?;
    if let Some(evt) = evt {
        yield_event(engine, cx, evt).await?;
    }
    Ok(())
}

/// `_stream_one_assistant_message(engine, context)` (`query.py:3559-4879`):
/// the loop of assistant messages of one user input. Each message opens a
/// stream (re-streamed in place on a recovery), passes the seams of the
/// turn's policies, lands in the history, and either finishes the run or
/// hands its calls to the tool round, whose results the next message is
/// built from.
pub async fn stream_one_assistant_message(
    engine: &QueryEngine,
    cx: &mut CallCx,
    context: RoundContext,
) -> Result<(), TurnError> {
    let flags = TurnFlagsCell::new(TurnFlags::default());
    let policies = policies::effective_policies(engine, cx)?;
    let mut max_messages = engine.rc().max_turns_per_run;
    let mut current_context = context;
    let mut previous_tool_results_ready_at: Option<f64> = None;
    // `stored_stream_error`: the failure a wind-down was started for, which
    // the provider-failure policy stores on the run's state.
    engine.with_state(cx, |s| s.stored_stream_error = None);

    loop {
        resume::reload_live_control(engine, cx).await?;
        dispatch::discard_answered_tool_outcomes(engine, cx).await?;
        background::background_wake_events(engine, cx).await?;
        // `turn_start` and `turn_budget` (`:3604-3642`).
        let stored = engine.with_state(cx, |s| s.stored_stream_error.clone());
        let budget = max_messages;
        let outcome = policies::consult(
            engine,
            cx,
            &policies,
            &flags,
            TurnCoordinate::TurnStart,
            |t| {
                t.turn_budget = budget;
                t.stored_stream_error = stored.clone();
            },
        )
        .await?;
        max_messages = turn_budget_after(&outcome, max_messages, &flags);
        match after_seam(engine, cx, &outcome, &mut current_context).await? {
            Some(Next::Return) => return Ok(()),
            Some(Next::NextMessage) => continue,
            None => {}
        }
        flags.with(|f| f.assistant_message_idx += 1);
        let budget = max_messages;
        let outcome = policies::consult(
            engine,
            cx,
            &policies,
            &flags,
            TurnCoordinate::TurnBudget,
            |t| {
                t.turn_budget = budget;
                t.stored_stream_error = stored;
            },
        )
        .await?;
        max_messages = turn_budget_after(&outcome, max_messages, &flags);
        match after_seam(engine, cx, &outcome, &mut current_context).await? {
            Some(Next::Return) => return Ok(()),
            Some(Next::NextMessage) => continue,
            None => {}
        }
        // Per-message recovery state (`:3646-3652`): a proactive pass that
        // completed before this message counts as its compaction attempt.
        engine.with_state(cx, |s| {
            let proactive = s.proactive_compaction_attempted_for_next_message;
            s.reset_recovery_state();
            s.proactive_compaction_attempted_for_next_message = false;
            if proactive {
                s.compaction_attempted_for_current_turn = true;
            }
        });
        let message_idx = flags.snapshot().assistant_message_idx;
        if message_idx > 1 {
            engine.with_state(cx, |s| s.begin_wire_round());
        }
        // ── message_start (`:3669-3677`).
        let start = turn_event(
            engine,
            EventType::MessageStart,
            obj(json!({
                "turn_id": engine.turn_id(),
                "model": engine.effective_model_name(),
                "role": "assistant",
            })),
        );
        yield_event(engine, cx, start).await?;

        // ── The stream loop with its in-place recoveries (`:3680-3918`).
        flags.with(|f| {
            f.terminal_yielded = false;
            f.backstop_armed = false;
            f.message_closed = false;
        });
        // What the last message admitted does not carry over: the limit is per
        // message, and call ids repeat from one message to the next.
        // A message that inherits another's count - the re-ask of a cut call, or
        // the same message entered again - is read to its end: whether it is
        // whole or cut again decides what the admission owes it and what the
        // message after it inherits, so its stream is never stopped early.
        let message_inherits_count = engine
            .slots()
            .with_unwitnessed(|r: &mut dispatch::RoundState| r.message_calls_carried);
        engine
            .slots()
            .with_unwitnessed(|r: &mut dispatch::RoundState| {
                r.unadmitted_tool_calls.clear();
                if r.message_calls_carried {
                    // The message the last one asked for again after a call it cut -
                    // or the one a run re-driven in the middle of a resume enters
                    // again: the same fan-out, so it spends what is left of that
                    // limit. Only one message inherits it.
                    r.message_calls_carried = false;
                } else {
                    r.message_calls_admitted = 0;
                }
            });
        let mut pending_tool_calls: Vec<ToolCall> = Vec::new();
        let mut history_tool_calls: Vec<ToolCall> = Vec::new();
        let mut tool_results_ready_at: Option<f64>;
        let stream_result = loop {
            let mut result = stream::StreamAttemptResult::default();
            tool_results_ready_at = previous_tool_results_ready_at.take();
            let history_len = engine.history().len();
            let model = engine.effective_model_name();
            // `turn_start`, `context_transform` and `request_prepare`
            // (`:3702-3745`).
            let (turn_start, evt) = fire_lifecycle(
                engine,
                cx,
                HookEvent::TurnStart,
                obj(json!({"assistant_message_idx": message_idx, "history_len": history_len})),
            )
            .await?;
            if let Some(evt) = evt {
                yield_event(engine, cx, evt).await?;
            }
            if !turn_start.allowed() {
                let stop = hook_denied_stop(engine, HookEvent::TurnStart, &turn_start);
                return yield_event(engine, cx, stop).await;
            }
            let (transform, evt) = fire_lifecycle(
                engine,
                cx,
                HookEvent::ContextTransform,
                obj(json!({
                    "history_len": history_len,
                    "system_prompt_sections": current_context.system_sections,
                    "active_language": current_context.active_language,
                })),
            )
            .await?;
            if let Some(evt) = evt {
                yield_event(engine, cx, evt).await?;
            }
            if !transform.allowed() {
                let stop = hook_denied_stop(engine, HookEvent::ContextTransform, &transform);
                return yield_event(engine, cx, stop).await;
            }
            // The rewrite a transform returns is the context this turn is
            // built from (`:3732`).
            apply_context_transform(&mut current_context, &transform.payload);
            let (prepare, evt) = fire_lifecycle(
                engine,
                cx,
                HookEvent::RequestPrepare,
                obj(json!({"model": model, "message_count": current_context.history.len()})),
            )
            .await?;
            if let Some(evt) = evt {
                yield_event(engine, cx, evt).await?;
            }
            if !prepare.allowed() {
                let stop = hook_denied_stop(engine, HookEvent::RequestPrepare, &prepare);
                return yield_event(engine, cx, stop).await;
            }
            // `_drive_one_stream`, then the usage and `response_received`;
            // a raise of any of them is the attempt's (`:3746-3791`).
            let call_cut = !(message_inherits_count
                || engine
                    .slots()
                    .with_unwitnessed(|r: &mut dispatch::RoundState| r.message_calls_carried));
            let end = match stream::drive_one_stream(
                engine,
                cx,
                &current_context,
                &mut result,
                tool_results_ready_at,
                call_cut,
            )
            .await
            {
                Ok(end) => end,
                // An exception the consumer threw in at one of the
                // attempt's events is raised inside the attempt's `try`
                // (`:3746`) and fails it as any raise there does.
                Err(TurnError::Port(error)) if cx.took_thrown() => {
                    stream::AttemptEnd::Raised(error)
                }
                Err(error) => return Err(error),
            };
            // The usage and `response_received` are inside the attempt's
            // inner `try` (`:3756-3779`): an exception the consumer throws in
            // at one of their events fails the attempt as a raise there does.
            let raised = match end {
                stream::AttemptEnd::Finished => match finish_attempt(engine, cx, &result).await {
                    Ok(()) => None,
                    Err(TurnError::Port(error)) if cx.took_thrown() => Some(error),
                    Err(error) => return Err(error),
                },
                stream::AttemptEnd::Raised(error) => Some(error),
            };
            let failure = match raised {
                None => None,
                Some(error) => {
                    let raised = error.raised();
                    let class = raised
                        .class()
                        .rsplit('.')
                        .next()
                        .unwrap_or("Exception")
                        .to_string();
                    let mut payload = Map::new();
                    payload.insert("error".into(), Value::from(raised.message().to_string()));
                    payload.insert("error_type".into(), Value::from(class));
                    let (_errored, evt) =
                        fire_lifecycle(engine, cx, HookEvent::RequestError, payload).await?;
                    match evt {
                        None => Some(error),
                        // The `request_error` event is yielded inside the
                        // outer `try` (`:3792`): what the consumer throws in
                        // there is the attempt's failure in place of the
                        // first one.
                        Some(evt) => match yield_event(engine, cx, evt).await {
                            Ok(()) => Some(error),
                            Err(TurnError::Port(thrown)) if cx.took_thrown() => Some(thrown),
                            Err(other) => return Err(other),
                        },
                    }
                }
            };
            if let Some(error) = failure {
                // Every way an attempt fails is one ranked decision
                // (`:3792-3833`).
                if terminal::forcing_this_request(engine)? {
                    result.tool_calls = terminal::drop_calls_a_forced_turn_does_not_admit(
                        engine,
                        result.tool_calls,
                    )?;
                }
                recovery::persist_partial_attempt_to_history(engine, &result)?;
                let failed = error.clone();
                let outcome = policies::consult(
                    engine,
                    cx,
                    &policies,
                    &flags,
                    TurnCoordinate::StreamFailed,
                    |t| t.stream_error = Some(failed),
                )
                .await?;
                max_messages = turn_budget_after(&outcome, max_messages, &flags);
                match outcome.directive {
                    TurnDirective::RestartTurn => {
                        if outcome.rebuild_context {
                            current_context =
                                recovery::rebuild_context_for_recovery(engine, cx).await?;
                        }
                        continue;
                    }
                    TurnDirective::EndTurn => {
                        // The message a held resume was re-streaming ends here,
                        // so the wind-down's message (or the end of the run) does
                        // not inherit its count.
                        dispatch::release_message_calls(engine);
                        let f = flags.snapshot();
                        if f.terminal_yielded || f.backstop_armed {
                            if outcome.rebuild_context {
                                current_context =
                                    recovery::rebuild_context_for_recovery(engine, cx).await?;
                            }
                            break result;
                        }
                        // The run was closed on an answer it had already
                        // delivered.
                        return Ok(());
                    }
                    // Nobody claimed the failure: it goes back as itself.
                    _ => return Err(TurnError::Port(error)),
                }
            }
            // A forced terminal turn carries only what its mode admits
            // (`:3841-3844`).
            if terminal::forcing_this_request(engine)? {
                result.tool_calls =
                    terminal::drop_calls_a_forced_turn_does_not_admit(engine, result.tool_calls)?;
            }
            // ── The output budget ran out before the round finished
            // (`:3851-3884`).
            let partial = recovery::partial_recorder(engine, &result);
            let (calls, finish) = (result.tool_calls.clone(), result.finish_reason.clone());
            // Whitespace ahead of the calls is not prose a resume could carry on
            // from.
            let (text_emitted, reasoning_emitted) = (
                !crate::runtime::query_engine::history::py_blank(&result.text_buffer),
                !result.reasoning_buffer.is_empty(),
            );
            let checkpoint = offered_cancel_checkpoint(engine, &flags, &policies);
            let outcome = policies::consult(
                engine,
                cx,
                &policies,
                &flags,
                TurnCoordinate::OutputTruncated,
                |t| {
                    t.pending_tool_calls = calls;
                    t.finish_reason = finish.unwrap_or_default();
                    t.text_emitted = text_emitted;
                    t.reasoning_emitted = reasoning_emitted;
                    t.record_partial_attempt = Some(partial);
                    // `cancel_checkpoint=partial(_cancel_checkpoint, ...)`
                    // (`query.py:3862`).
                    t.cancel_checkpoint = Some(checkpoint);
                },
            )
            .await;
            let outcome = outcome?;
            max_messages = turn_budget_after(&outcome, max_messages, &flags);
            match outcome.directive {
                TurnDirective::RestartTurn => {
                    if outcome.rebuild_context {
                        current_context =
                            recovery::rebuild_context_for_recovery(engine, cx).await?;
                    }
                    continue;
                }
                TurnDirective::EndTurn => {
                    let f = flags.snapshot();
                    if f.terminal_tool_completed {
                        return complete_via_terminal_tool(engine, cx, &flags, &policies).await;
                    }
                    if f.terminal_yielded || f.backstop_armed || f.message_closed {
                        if outcome.rebuild_context {
                            current_context =
                                recovery::rebuild_context_for_recovery(engine, cx).await?;
                        }
                        break result;
                    }
                    return Ok(());
                }
                _ => {}
            }
            // Normal completion: `stream_settled` (`:3888-3918`).
            pending_tool_calls = result.tool_calls.clone();
            history_tool_calls = result.tool_calls.clone();
            let (calls, finish) = (pending_tool_calls.clone(), result.finish_reason.clone());
            // `stream_repeat_guard=partial(_strip_stream_repeat, engine,
            // stream_result)` (`:3902`): the probe works on a cell holding
            // the round, whose buffers come back after the consultation.
            let probe = Arc::new(LevelLock::new(Level::Cell, result.clone()));
            let repeat_probe = {
                let (probe, engine) = (probe.clone(), engine.clone());
                let guard: crate::contracts::turn_policy::StreamRepeatGuard = Arc::new(move || {
                    probe
                        .with(|round| stream::strip_stream_repeat(&engine, round))
                        .ok()
                        .flatten()
                });
                guard
            };
            let outcome = policies::consult(
                engine,
                cx,
                &policies,
                &flags,
                TurnCoordinate::StreamSettled,
                |t| {
                    t.pending_tool_calls = calls;
                    t.finish_reason = finish.unwrap_or_default();
                    t.stream_repeat_guard = Some(repeat_probe);
                },
            )
            .await?;
            probe.with(|round| {
                result.text_buffer = std::mem::take(&mut round.text_buffer);
                result.reasoning_buffer = std::mem::take(&mut round.reasoning_buffer);
            });
            if let Some(calls) = outcome.tool_calls {
                pending_tool_calls = calls;
            }
            if !crate::runtime::query_engine::history::py_blank(&result.text_buffer)
                || !pending_tool_calls.is_empty()
            {
                // Something to act on ends the recovery stretch.
                engine.settle_recovery_budget(Some(cx))?;
            }
            // The message settled, so a resume of it is over: what it spent is
            // no longer lent to whatever opens next.
            dispatch::release_message_calls(engine);
            break result;
        };

        // `turn_end` of the message (`:3924-3946`).
        let f = flags.snapshot();
        let (_turn_end, evt) = fire_lifecycle(
            engine,
            cx,
            HookEvent::TurnEnd,
            with_stream_cut(
                obj(json!({
                    "assistant_message_idx": f.assistant_message_idx,
                    "finish_reason": stream_result.finish_reason,
                    "tool_call_count": if f.message_closed {
                        stream_result.tool_calls.len()
                    } else {
                        pending_tool_calls.len()
                    },
                    "terminal": f.terminal_yielded,
                })),
                &stream_result,
            ),
        )
        .await?;
        if let Some(evt) = evt {
            yield_event(engine, cx, evt).await?;
        }
        if f.terminal_yielded {
            return Ok(());
        }
        if f.backstop_armed {
            continue;
        }

        // A message the output cap cut and a policy closed as an ordinary one:
        // its calls are answered, so the next message opens at the top of the
        // loop, where the run's bounds are read before it does.
        if f.message_closed {
            // The provider answered with something the run acted on, which ends
            // the recovery stretch the same way a normal completion does.
            engine.settle_recovery_budget(Some(cx))?;
            previous_tool_results_ready_at = Some(ready_now(engine));
            engine
                .slots()
                .with_unwitnessed(|r: &mut dispatch::RoundState| r.unadmitted_tool_calls.clear());
            let mut end = MessageEnd {
                max_messages,
                current_context,
                leave: false,
                stream_cut: stream_result.stream_cut,
            };
            end_message_with_results(engine, cx, &flags, &policies, &mut end).await?;
            max_messages = end.max_messages;
            current_context = end.current_context;
            if end.leave {
                return Ok(());
            }
            continue;
        }

        // A round with nothing the run can use (`:3951-3973`).
        let text_buffer = stream_result.text_buffer.clone();
        let reasoning_buffer = stream_result.reasoning_buffer.clone();
        let finish_reason = stream_result.finish_reason.clone().unwrap_or_default();
        let partial = recovery::partial_recorder(engine, &stream_result);
        let (tool_calls_pending, tool_results_ready) = (
            !pending_tool_calls.is_empty(),
            tool_results_ready_at.is_some(),
        );
        let outcome = policies::consult(
            engine,
            cx,
            &policies,
            &flags,
            TurnCoordinate::EmptyModelTurn,
            |t| {
                t.text_emitted = !text_buffer.is_empty();
                t.reasoning_emitted = !reasoning_buffer.is_empty();
                t.reasoning_chars = reasoning_buffer.chars().count() as i64;
                t.finish_reason = finish_reason.clone();
                t.stream_cut_reason = stream_result.stream_cut_reason.clone();
                t.tool_calls_pending = tool_calls_pending;
                t.tool_results_ready = tool_results_ready;
                t.record_partial_attempt = Some(partial);
            },
        )
        .await;
        let outcome = outcome?;
        max_messages = turn_budget_after(&outcome, max_messages, &flags);
        match after_seam(engine, cx, &outcome, &mut current_context).await? {
            Some(Next::Return) => return Ok(()),
            Some(Next::NextMessage) => continue,
            None => {}
        }

        // ── The assistant message into the history (`:3976-4006`).
        let mut blocks: Vec<ContentBlock> = Vec::new();
        if !text_buffer.is_empty() {
            blocks.extend(stream::split_answer_text_blocks(
                &text_buffer,
                stream_result.narration_prefix_chars,
            )?);
        }
        let calls = if history_tool_calls.is_empty() {
            &pending_tool_calls
        } else {
            &history_tool_calls
        };
        for tc in calls {
            blocks.push(ContentBlock::ToolUse(ToolUseBlock {
                tool_call_id: tc.id.clone(),
                name: tc.name.clone(),
                arguments_json: crate::json_utils::encode::dumps_serde(
                    &Value::Object(tc.arguments.clone()),
                    crate::json_utils::encode::DumpOptions::default().utf8(),
                ),
            }));
        }
        if !blocks.is_empty() {
            let mut answer = Message::new(MessageRole::Assistant, blocks);
            if stream_result.finish_reason.as_deref() == Some("stop")
                && pending_tool_calls
                    .iter()
                    .any(|tc| tc.args_partial_truncated)
            {
                answer.metadata.insert(
                    crate::contracts::types::PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.into(),
                    Value::Bool(true),
                );
            }
            answer.reasoning_content =
                (!reasoning_buffer.is_empty()).then(|| reasoning_buffer.clone());
            answer.reasoning_items = (!stream_result.reasoning_items.is_empty())
                .then(|| stream_result.reasoning_items.clone());
            engine.with_state(cx, |s| s.history.push(answer));
        }

        // A tool call the model started and never finished (`:4012-4035`).
        let (calls, finish) = (pending_tool_calls.clone(), finish_reason.clone());
        let checkpoint = offered_cancel_checkpoint(engine, &flags, &policies);
        let outcome = policies::consult(
            engine,
            cx,
            &policies,
            &flags,
            TurnCoordinate::ToolCallsReady,
            |t| {
                t.pending_tool_calls = calls;
                t.finish_reason = finish;
                // `cancel_checkpoint=partial(_cancel_checkpoint, ...)`
                // (`query.py:4018`).
                t.cancel_checkpoint = Some(checkpoint);
            },
        )
        .await?;
        match outcome.directive {
            TurnDirective::EndTurn => {
                if flags.snapshot().terminal_tool_completed {
                    complete_via_terminal_tool(engine, cx, &flags, &policies).await?;
                    return Ok(());
                }
                if !flags.snapshot().message_closed {
                    return Ok(());
                }
                // A call the model cut under an ordinary finish: the siblings ran
                // and the cut calls are answered, so the message ends where every
                // message that made tool calls ends.
                previous_tool_results_ready_at = Some(ready_now(engine));
                engine
                    .slots()
                    .with_unwitnessed(|r: &mut dispatch::RoundState| {
                        r.unadmitted_tool_calls.clear();
                    });
                let mut end = MessageEnd {
                    max_messages,
                    current_context,
                    leave: false,
                    stream_cut: stream_result.stream_cut,
                };
                end_message_with_results(engine, cx, &flags, &policies, &mut end).await?;
                max_messages = end.max_messages;
                current_context = end.current_context;
                if end.leave {
                    return Ok(());
                }
                continue;
            }
            TurnDirective::RestartTurn => {
                previous_tool_results_ready_at = Some(ready_now(engine));
                if outcome.rebuild_context {
                    current_context = recovery::rebuild_context_for_recovery(engine, cx).await?;
                }
                continue;
            }
            _ => {}
        }

        // ── No tool calls: the finish (`:4038-4105`).
        if pending_tool_calls.is_empty() {
            cancel_checkpoint(engine, cx, &flags, &policies).await?;
            if flags.snapshot().terminal_yielded {
                return Ok(());
            }
            let mut restart = false;
            for seam in policies::FINISH_SEAMS {
                let stored = engine.with_state(cx, |s| s.stored_stream_error.clone());
                let (text_emitted, reasoning_emitted) =
                    (!text_buffer.is_empty(), !reasoning_buffer.is_empty());
                let outcome = policies::consult(engine, cx, &policies, &flags, seam, |t| {
                    t.stored_stream_error = stored;
                    t.text_emitted = text_emitted;
                    t.reasoning_emitted = reasoning_emitted;
                })
                .await?;
                max_messages = turn_budget_after(&outcome, max_messages, &flags);
                match after_seam(engine, cx, &outcome, &mut current_context).await? {
                    Some(Next::Return) => return Ok(()),
                    Some(Next::NextMessage) => {
                        restart = true;
                        break;
                    }
                    None => {}
                }
            }
            if restart {
                continue;
            }
            maybe_run_settled(engine, cx).await?;
            resume::reload_live_control(engine, cx).await?;
            if let Some(evt) = resume::inject_follow_up_into_history(engine)? {
                yield_event(engine, cx, evt).await?;
                resume::persist_live_control(engine, cx).await?;
                // `engine._run_settled_emitted = False` (`:4100`): the
                // follow-up is a new stretch of the run, settled anew.
                engine.with_state_host(|s| s.run_settled_emitted = false);
                max_messages = max_messages.max(flags.snapshot().assistant_message_idx + 1);
                current_context = recovery::rebuild_context_for_recovery(engine, cx).await?;
                continue;
            }
            engine.transition_to(LoopState::Completed)?;
            return Ok(());
        }

        // ── The tool round (`:4124-4815`).
        cancel_checkpoint(engine, cx, &flags, &policies).await?;
        if flags.snapshot().terminal_yielded {
            return Ok(());
        }
        let round = dispatch::dispatch_tool_calls(
            engine,
            cx,
            &flags,
            &policies,
            &pending_tool_calls,
            &mut max_messages,
        )
        .await?;
        let f = flags.snapshot();
        // A cancellation checkpoint inside the round ended the run
        // (`if flags.terminal_yielded: return`, `query.py:4298`): the
        // policy has emitted the whole ending.
        if f.terminal_yielded {
            return Ok(());
        }
        if f.approval_pending {
            if let Some(first) = round.parked_calls.first() {
                engine.transition_to(LoopState::Awaiting)?;
                persist_snapshot(engine, cx).await?;
                let evt = dispatch::interrupt_parked_event(engine, first)?;
                yield_event(engine, cx, evt).await?;
            }
            return Ok(());
        }
        if f.terminal_tool_completed {
            return complete_via_terminal_tool(engine, cx, &flags, &policies).await;
        }

        // ── message_stop (tool_use) between messages (`:4818-4828`).
        previous_tool_results_ready_at = Some(ready_now(engine));
        let mut end = MessageEnd {
            max_messages,
            current_context,
            leave: false,
            stream_cut: stream_result.stream_cut,
        };
        end_message_with_results(engine, cx, &flags, &policies, &mut end).await?;
        max_messages = end.max_messages;
        current_context = end.current_context;
        if end.leave {
            return Ok(());
        }
    }
}

/// `_MessageEnd` (`query.py:5031`): what the end of an assistant message that
/// made tool calls leaves behind.
///
/// The driver owns the turn budget and the context the next stream is built
/// from; [`end_message_with_results`] moves them on, and says whether the
/// driver is to return instead of opening another message.
#[non_exhaustive]
pub struct MessageEnd {
    /// The turn budget.
    pub max_messages: i64,
    /// The context the next stream is built from.
    pub current_context: RoundContext,
    /// Whether the driver returns instead of opening another message.
    pub leave: bool,
    /// The run stopped reading the message, so its usage may be an estimate.
    pub stream_cut: bool,
}

/// `_end_message_with_results(engine, flags, policies, end)` (`query.py:5042`):
/// the end every assistant message that made tool calls goes through.
///
/// Its results are in history and the next stream is about to be built from
/// all of it: the seam where the transcript grows, so the one the
/// per-iteration compaction gate, the turn-end policies and the steer
/// injection sit at. A message the output cap cut and a policy closed as an
/// ordinary one ends here too - it is the message that appended the most.
pub async fn end_message_with_results(
    engine: &QueryEngine,
    cx: &mut CallCx,
    flags: &TurnFlagsCell,
    policies: &TurnPolicyRegistry,
    end: &mut MessageEnd,
) -> Result<(), TurnError> {
    let usage = engine.total_usage();
    let mut stop_payload = obj(json!({
        "turn_id": engine.turn_id(),
        "stop_reason": StopReason::ToolUse.as_str(),
        "tokens_used": tokens_used_payload(&usage),
        "cache_hit_rate": usage.this_turn_cache_hit_rate(),
    }));
    if end.stream_cut {
        // The usage of a message the run stopped reading may be its own
        // estimate; the numbers stay numbers and this says so.
        stop_payload.insert("stream_cut".into(), Value::Bool(true));
    }
    let stop = turn_event(engine, EventType::MessageStop, stop_payload);
    yield_event(engine, cx, stop).await?;

    // The compaction gate after the results landed (`:4833-4855`).
    if engine.rc().compaction_per_iteration_enabled {
        let snapshot = engine.history();
        let estimate = engine.estimate_history(&snapshot);
        compaction_round::calibrate_near_compaction_trigger(engine, cx, &estimate).await?;
    }
    let outcome = policies::consult(
        engine,
        cx,
        policies,
        flags,
        TurnCoordinate::IterationEnd,
        |_| {},
    )
    .await?;
    end.max_messages = turn_budget_after(&outcome, end.max_messages, flags);
    match after_seam(engine, cx, &outcome, &mut end.current_context).await? {
        Some(Next::Return) => {
            end.leave = true;
            return Ok(());
        }
        Some(Next::NextMessage) => return Ok(()),
        None => {}
    }
    let outcome = policies::consult(engine, cx, policies, flags, TurnCoordinate::TurnEnd, |t| {
        t.dispatched_tools = true
    })
    .await?;
    end.max_messages = turn_budget_after(&outcome, end.max_messages, flags);
    match after_seam(engine, cx, &outcome, &mut end.current_context).await? {
        Some(Next::Return) => {
            end.leave = true;
            return Ok(());
        }
        Some(Next::NextMessage) => return Ok(()),
        None => {}
    }

    // ── The next message's context (`:4858-4875`).
    resume::reload_live_control(engine, cx).await?;
    background::background_wake_events(engine, cx).await?;
    if let Some(evt) = resume::inject_steer_into_history(engine)? {
        yield_event(engine, cx, evt).await?;
        // The next message answers the user's steer, not the call this one cut:
        // it opens with a limit of its own.
        dispatch::release_message_calls(engine);
        resume::persist_live_control(engine, cx).await?;
    }
    end.current_context = RoundContext::next(engine, cx).await?;
    Ok(())
}

/// `_emit_llm_terminal(engine, exc, kind=...)` (`query.py:6300`).
pub async fn emit_llm_terminal(
    engine: &QueryEngine,
    exc: &crate::ports::PortError,
    kind: &str,
    out: &mut dyn crate::runtime::turn_policies::EventSink,
) -> Result<(), crate::runtime::turn_policies::PolicyStop> {
    use crate::runtime::error_kinds::INTERNAL_ERROR_KIND;
    let llm = crate::runtime::loop_strategies::llm_error_of(exc);
    let raised = exc.raised();
    // A typed LLM failure keeps the caller's kind; anything else is this
    // process crashing.
    let kind = if llm.is_none() {
        let config = engine.config();
        tracing::warn!(
            target: "protocore.runtime.query",
            exc_info = exc as &(dyn std::error::Error + 'static),
            "DIAG query.internal_error run={} tenant={} turn={} exception={} message={}",
            config.run_id,
            config.tenant_id,
            engine.turn_id(),
            raised.class().rsplit('.').next().unwrap_or("Exception"),
            raised.message()
        );
        INTERNAL_ERROR_KIND
    } else {
        kind
    };
    helpers::synthesize_missing_tool_results(engine)
        .map_err(crate::runtime::turn_policies::PolicyStop::from)?;
    let from = engine.state();
    let skip = kind != INTERNAL_ERROR_KIND && engine.rc().skip_terminal_hooks_on_llm_error;
    engine.with_state_host(|s| s.skip_terminal_hooks = skip);
    engine
        .transition_to(LoopState::Failed)
        .map_err(crate::runtime::turn_policies::PolicyStop::from)?;
    out.emit(state_change(engine, from, LoopState::Failed, kind))
        .await?;
    let mut error_payload = Map::new();
    error_payload.insert("kind".into(), Value::from(kind));
    error_payload.insert("message".into(), Value::from(raised.message().to_string()));
    // The verdict as the raised error carried it (`query.py:6396-6411`): the
    // reason whatever its taxonomy, and each flag the verdict has.
    if let Some(classified) = llm.as_ref().and_then(|e| e.classified_fields()) {
        if let Some(reason) = classified.reason {
            error_payload.insert("classified_reason".into(), reason);
        }
        for (key, flag) in [
            ("retryable", classified.retryable),
            ("should_compress", classified.should_compress),
            ("should_fallback", classified.should_fallback),
        ] {
            if let Some(flag) = flag {
                error_payload.insert(key.into(), Value::Bool(flag));
            }
        }
    }
    let cause = crate::contracts::outcome::RunCause {
        kind: kind.to_string(),
        detail: raised.message().to_string(),
        failure: llm
            .as_ref()
            .and_then(crate::contracts::llm::provider_failure_of),
    };
    engine.with_state_host(|s| s.run_cause = Some(cause));
    out.emit(turn_event(engine, EventType::Error, error_payload))
        .await?;
    let stop = turn_event(
        engine,
        EventType::MessageStop,
        obj(json!({"turn_id": engine.turn_id(), "stop_reason": StopReason::Error.as_str()})),
    );
    out.emit(stop).await?;
    Ok(())
}

/// `settled = _maybe_run_settled_event(engine)` and `if settled is not
/// None: yield settled` (`query.py:2700`, `:2745`, `:4092`).
async fn maybe_run_settled(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    if let Some(settled) = run_settled::maybe_run_settled_event(engine) {
        yield_event(engine, cx, settled).await?;
    }
    Ok(())
}

/// What `_classify_reasoning_effort` (`query.py:3098`) reads of the engine
/// and writes to it.
impl effort_classifier::EffortHost for QueryEngine {
    fn classifier(&self) -> Option<Arc<dyn crate::ports::policy::ReasoningEffortClassifier>> {
        self.config().reasoning_effort_classifier.clone()
    }
    fn already_classified(&self) -> bool {
        self.with_state_host(|s| s.reasoning_effort_classified)
    }
    fn live_effort_in_force(&self) -> bool {
        self.with_state_host(|s| s.live_reasoning_effort.is_some())
    }
    fn mark_classified(&self) {
        self.with_state_host(|s| s.reasoning_effort_classified = true);
    }
    fn base_effort(&self) -> String {
        self.config().reasoning_effort.clone()
    }
    fn tenant_id(&self) -> String {
        self.config().tenant_id.clone()
    }
    fn run_id(&self) -> String {
        self.config().run_id.clone()
    }
    fn session_id(&self) -> String {
        self.config().session_id.clone()
    }
    fn turn_id(&self) -> String {
        QueryEngine::turn_id(self)
    }
    fn model(&self) -> String {
        self.effective_model_name()
    }
    fn latest_user_message(&self) -> Option<Message> {
        QueryEngine::latest_user_message(self).map(|m| (*m).clone())
    }
    fn state(&self) -> LoopState {
        QueryEngine::state(self)
    }
    fn set_classified_effort(&self, effort: &str) {
        self.with_state_host(|s| s.classified_reasoning_effort = Some(effort.to_string()));
    }
}

/// What `_maybe_run_settled_event` (`query.py:1230`) reads of the engine and
/// writes to it.
impl run_settled::SettledHost for QueryEngine {
    fn run_settled_enabled(&self) -> bool {
        self.rc().run_settled_enabled
    }
    fn run_settled_emitted(&self) -> bool {
        self.with_state_host(|s| s.run_settled_emitted)
    }
    fn latch_run_settled(&self) {
        self.with_state_host(|s| s.run_settled_emitted = true);
    }
    fn state(&self) -> LoopState {
        QueryEngine::state(self)
    }
    fn run_id(&self) -> String {
        self.config().run_id.clone()
    }
    fn turn_id(&self) -> String {
        QueryEngine::turn_id(self)
    }
    fn has_final_answer(&self) -> bool {
        QueryEngine::has_final_answer(self)
    }
    fn tool_call_ledger(&self) -> Vec<Map<String, Value>> {
        QueryEngine::tool_call_ledger(self)
    }
    fn tool_call_ledger_truncated(&self) -> bool {
        QueryEngine::tool_call_ledger_truncated(self)
    }
}

/// One estimate of the history, made once per round: the calibrated figure
/// the compaction gate reads and the uncalibrated one the request's prompt
/// estimate is built from.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct HistoryEstimate {
    /// The estimate scaled by the provider's calibration, which the compaction gate reads.
    pub calibrated: i64,
    /// The estimate without the calibration, which the provider-side budget reads.
    pub uncalibrated: i64,
}

impl HistoryEstimate {
    /// The estimate of `history` under the engine's calibration.
    pub fn of(
        history: &[Arc<Message>],
        rc: &crate::contracts::runtime_constants::LoopConstants,
    ) -> Self {
        let (calibrated, uncalibrated) = estimate_history_tokens_both(history.iter(), rc);
        Self {
            calibrated,
            uncalibrated,
        }
    }
}

/// `_emit_voluntary_completion` (`query.py:1037-1062`): the closing
/// `message_stop` of a model that finished on its own. During a wind-down it
/// is preceded by the `soft_stop_finalized` state change
/// (`_soft_stop.finalize`) and carries `stop_reason="soft_stop"`.
pub fn voluntary_completion_events(
    engine: &QueryEngine,
) -> Result<Vec<TurnEvent>, crate::ports::PortError> {
    let mut events = Vec::with_capacity(2);
    if let Some(finalized) = terminal::soft_stop_finalize(engine)? {
        events.push(finalized);
    }
    let stop_reason = if crate::runtime::soft_stop::is_armed(engine) {
        crate::runtime::turn_policies::soft_stop_causes::STOP_REASON
    } else {
        "end_turn"
    };
    let usage = engine.total_usage();
    events.push(turn_event(
        engine,
        EventType::MessageStop,
        obj(json!({
            "turn_id": engine.turn_id(),
            "stop_reason": stop_reason,
            "tokens_used": tokens_used_payload(&usage),
            "cache_hit_rate": usage.this_turn_cache_hit_rate(),
        })),
    ));
    Ok(events)
}

/// `_tokens_used_payload` (`query.py:12979`).
pub fn tokens_used_payload(usage: &crate::runtime::usage::TokenUsage) -> Value {
    json!({
        "input": usage.this_turn_input,
        "output": usage.this_turn_output,
        "total": usage.this_turn_total(),
        "cache_read": usage.this_turn_cache_read,
        "cache_creation": usage.this_turn_cache_creation,
    })
}

/// `_safe_hook_invoke(engine, event, payload)` (`query.py:13608`): the
/// hooks' verdict, an allow when a hook raised (logged, isolated).
pub async fn safe_hook_invoke(
    engine: &QueryEngine,
    cx: &CallCx,
    event: HookEvent,
    payload: Map<String, Value>,
) -> Result<crate::contracts::hooks::HookResult, TurnError> {
    let tenant_id = engine.config().tenant_id.clone();
    let hooks = cx.ports().hooks.clone();
    match cancellable_task(cx.cancel(), hooks.invoke(cx, event, payload, &tenant_id)).await? {
        Ok(result) => Ok(result),
        Err(e @ crate::ports::PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: "protocore.runtime.query",
                "hook invoke raised for event={}; isolating",
                event.as_str()
            );
            Ok(crate::contracts::hooks::HookResult {
                action: HookAction::Allow,
                reason: "hook dispatch failed".into(),
                ..Default::default()
            })
        }
        Err(other) => Err(other.into()),
    }
}

/// `_provider_call_category(engine)` (`query.py:1953`).
pub fn provider_call_category(engine: &QueryEngine) -> &'static str {
    if engine.config().parent_run_id.is_some() {
        "subagent_call"
    } else {
        "agent_call"
    }
}

/// `_observability_context(engine, *, call_purpose, call_category)`
/// (`query.py:1675`): who a provider call is made for, and why.
pub fn observability_context(
    engine: &QueryEngine,
    call_purpose: &str,
    call_category: &str,
) -> crate::contracts::llm::LLMObservabilityContext {
    let config = engine.config();
    crate::contracts::llm::LLMObservabilityContext {
        tenant_id: Some(config.tenant_id.clone()),
        run_id: Some(config.run_id.clone()),
        parent_run_id: config.parent_run_id.clone(),
        session_id: Some(config.session_id.clone()),
        principal_id: None,
        agent_id: config.subagent_id.clone(),
        call_purpose: Some(call_purpose.into()),
        call_category: Some(call_category.into()),
        cache_key: config.cache_key.clone(),
    }
}

/// `_policy_message_stop(engine, stop_reason)` (`query.py:902`): the
/// end-of-turn frame, on a policy that has ended the turn.
pub fn policy_message_stop(engine: &QueryEngine, stop_reason: &str) -> TurnEvent {
    turn_event(
        engine,
        EventType::MessageStop,
        obj(json!({"turn_id": engine.turn_id(), "stop_reason": stop_reason})),
    )
}

/// `_policy_truncation_result_event(engine, tool_call_id, message)`
/// (`query.py:766`): the error result a call that was never dispatched
/// leaves on the wire.
pub fn policy_truncation_result_event(
    engine: &QueryEngine,
    tool_call_id: &str,
    message: &str,
) -> TurnEvent {
    turn_event(
        engine,
        EventType::ToolResult,
        obj(json!({
            "tool_call_id": tool_call_id,
            "success": false,
            "is_error": true,
            "error": {"kind": "tool_call_truncated", "message": message},
            "content_blocks": [{"type": "text", "text": message}],
        })),
    )
}

/// `_policy_loop_guard_event(engine, kind, nudge_index, stripped_chars)`
/// (`query.py:1290`).
pub fn policy_loop_guard_event(
    engine: &QueryEngine,
    kind: &str,
    nudge_index: i64,
    stripped_chars: i64,
) -> TurnEvent {
    turn_event(
        engine,
        EventType::LoopGuardFired,
        obj(json!({
            "kind": kind,
            "nudge_index": nudge_index,
            "stripped_chars": stripped_chars,
        })),
    )
}

/// `_policy_state_payload_event(engine, payload)` (`query.py:729`): a
/// state change carrying the payload a policy composed.
pub fn policy_state_payload_event(engine: &QueryEngine, payload: Map<String, Value>) -> TurnEvent {
    turn_event(engine, EventType::StateChanged, payload)
}

/// `_policy_state_change(engine, reason)` (`query.py:928`): a state change
/// that reports no transition.
pub fn policy_state_change(engine: &QueryEngine, reason: &str) -> TurnEvent {
    let state = engine.state().as_str();
    turn_event(
        engine,
        EventType::StateChanged,
        obj(json!({"from": state, "to": state, "reason": reason})),
    )
}

/// `_spend_short_answer_repair(engine)` (`query.py:897`): the run's single
/// repair of an answer that was merely too short.
pub fn spend_short_answer_repair(engine: &QueryEngine) {
    engine.with_state_host(|s| s.finalize_prose_gate_used = true);
}

/// `_policy_commit_usage(engine, kind=..., input_tokens=..., output_tokens=...,
/// success=...)` (`query.py:546`): what a failed attempt spent, on the usage
/// ledger.
pub fn policy_commit_usage(
    engine: &QueryEngine,
    cx: &CallCx,
    kind: &str,
    input_tokens: i64,
    output_tokens: i64,
    success: bool,
) -> Result<Option<TurnEvent>, TurnError> {
    commit_usage(
        engine,
        cx,
        usage(kind, input_tokens, output_tokens, success),
    )
}

/// `_policy_log_stream_failure(engine, exc)` (`query.py:674`, `name`
/// `query.stream_failed`) and `_policy_log_stream_crash(engine, exc)`
/// (`:692`, `query.stream_crashed`, with the traceback).
pub fn policy_log_stream_error(
    engine: &QueryEngine,
    name: &str,
    exc: &crate::ports::PortError,
    traceback: bool,
) {
    let raised = exc.raised();
    let config = engine.config();
    let exception = raised.class().rsplit('.').next().unwrap_or("Exception");
    if traceback {
        tracing::warn!(
            target: "protocore.runtime.query",
            exc_info = exc as &(dyn std::error::Error + 'static),
            "DIAG {} run={} tenant={} turn={} exception={} message={}",
            name,
            config.run_id,
            config.tenant_id,
            engine.turn_id(),
            exception,
            raised.message()
        );
    } else {
        tracing::warn!(
            target: "protocore.runtime.query",
            "DIAG {} run={} tenant={} turn={} exception={} message={}",
            name,
            config.run_id,
            config.tenant_id,
            engine.turn_id(),
            exception,
            raised.message()
        );
    }
}

/// `tool_defs = build_tool_surface(engine)` (`tool_deferral.py:856`,
/// called `query.py:2601` and `:4865`): the definitions the next request
/// advertises.
fn build_tool_surface(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<Vec<ToolDefinition>, TurnError> {
    Ok(crate::runtime::tool_deferral::build_tool_surface(
        engine, cx,
    )?)
}

/// The turn's policy set and its consultations (`_effective_policies`,
/// `_turn_at`, `policies.apply`).
pub mod policies {
    use std::sync::Arc;

    use futures::future::BoxFuture;

    use super::{QueryEngine, TurnError, turn_event, voluntary_completion_events, yield_event};
    use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnFlagsCell};
    use crate::contracts::types::SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE;
    use crate::exec::emitter::Closed;
    use crate::ports::PortError;
    use crate::ports::drive::CallCx;
    use crate::ports::policy::TurnState;
    use crate::runtime::events::envelope::TurnEvent;
    use crate::runtime::events::types::EventType;
    use crate::runtime::turn_policies::answer_floor::{AnswerFloorArgs, AnswerFloorPolicy};
    use crate::runtime::turn_policies::cancellation::CancellationPolicy;
    use crate::runtime::turn_policies::compaction::{PerIterationCompactionPolicy, compactor};
    use crate::runtime::turn_policies::empty_completion::{
        EmptyCompletionGuardArgs, EmptyCompletionGuardPolicy,
    };
    use crate::runtime::turn_policies::empty_model_turn::{
        EmptyModelTurnArgs, EmptyModelTurnPolicy,
    };
    use crate::runtime::turn_policies::longfile::{LongFileConvergencePolicy, long_file_drive};
    use crate::runtime::turn_policies::provider_failure::{
        ProviderFailureArgs, ProviderFailurePolicy,
    };
    use crate::runtime::turn_policies::repeat_guard::StreamLoopGuardPolicy;
    use crate::runtime::turn_policies::run_ceilings::{RunCeilingsArgs, RunCeilingsPolicy};
    use crate::runtime::turn_policies::terminal_tool_finish::TerminalToolFinishPolicy;
    use crate::runtime::turn_policies::{
        EventSink, HostTurnPolicy, NativeTurnPolicy, PolicyStop, TurnPolicyRegistry, event_source,
    };

    /// `_FINISH_SEAMS` (`query.py:1070`).
    pub const FINISH_SEAMS: [TurnCoordinate; 4] = [
        TurnCoordinate::TurnEnd,
        TurnCoordinate::FinishNudge,
        TurnCoordinate::AnswerFloor,
        TurnCoordinate::VoluntaryFinish,
    ];

    /// The pin's core set (`_CORE_TURN_POLICIES`, `query.py:14204-14393` at 032b960):
    /// every policy by name, the line its constructor stands on and the
    /// coordinates it answers at (`turn_policies/*.py`, `coordinates`).
    pub const PIN_CORE_SET: [(&str, u32, &[TurnCoordinate]); 13] = [
        (
            "longfile_convergence",
            14206,
            &[
                TurnCoordinate::TurnEnd,
                TurnCoordinate::VoluntaryFinish,
                TurnCoordinate::TerminalToolFinish,
            ],
        ),
        ("answer_floor", 14210, &[TurnCoordinate::AnswerFloor]),
        (
            "run_ceilings",
            14220,
            &[TurnCoordinate::TurnStart, TurnCoordinate::TurnBudget],
        ),
        ("empty_model_turn", 14237, &[TurnCoordinate::EmptyModelTurn]),
        (
            "empty_completion_guard",
            14266,
            &[
                TurnCoordinate::VoluntaryFinish,
                TurnCoordinate::TerminalToolFinish,
            ],
        ),
        (
            "per_iteration_compaction",
            14276,
            &[TurnCoordinate::IterationEnd],
        ),
        (
            "terminal_nudge",
            14281,
            &[TurnCoordinate::TurnStart, TurnCoordinate::FinishNudge],
        ),
        ("cancellation", 14302, &[TurnCoordinate::CancelCheckpoint]),
        (
            "output_cap_recovery",
            14303,
            &[TurnCoordinate::OutputTruncated],
        ),
        (
            "terminal_tool_finish",
            14337,
            &[TurnCoordinate::TerminalToolFinish],
        ),
        ("stream_loop_guard", 14338, &[TurnCoordinate::StreamSettled]),
        (
            "provider_failure",
            14347,
            &[
                TurnCoordinate::StreamFailed,
                TurnCoordinate::StreamSettled,
                TurnCoordinate::FinishNudge,
            ],
        ),
        (
            "truncated_tool_call_recovery",
            14375,
            &[TurnCoordinate::ToolCallsReady],
        ),
    ];

    /// A policy of the pin's core set the native set does not build yet,
    /// and the test of whether the pin's policy would act at a coordinate:
    /// where it would, the consultation refuses loudly rather than answer
    /// `proceed` for it. A host that installs a policy under the name takes
    /// the decision over, and nothing is refused.
    #[non_exhaustive]
    pub struct NotBuilt {
        /// The policy's name.
        pub name: &'static str,
        /// The reference's class.
        pub class: &'static str,
        /// The area whose primitives the policy waits for.
        pub area: &'static str,
        /// Whether the pin's policy would do anything at `coordinate` of
        /// this run (`true` where that cannot be told).
        pub acts: fn(&QueryEngine, TurnCoordinate) -> bool,
    }

    /// Every policy of [`PIN_CORE_SET`] that [`skeleton_core_policies`]
    /// does not build. Together they are the pin's set, name for name.
    pub const NOT_BUILT: [NotBuilt; 0] = [];

    /// The pin's policy not built natively that would act at `coordinate`,
    /// absent from `policies`: refused, naming it.
    pub fn refuse_not_built(
        engine: &QueryEngine,
        policies: &TurnPolicyRegistry,
        coordinate: TurnCoordinate,
    ) -> Result<(), TurnError> {
        for absent in &NOT_BUILT {
            let at = PIN_CORE_SET
                .iter()
                .find(|(name, _, _)| *name == absent.name)
                .is_some_and(|(_, _, coordinates)| coordinates.contains(&coordinate));
            if !at || policies.policies().iter().any(|p| p.name() == absent.name) {
                continue;
            }
            if (absent.acts)(engine, coordinate) {
                let line = PIN_CORE_SET
                    .iter()
                    .find(|(name, _, _)| *name == absent.name)
                    .map_or(0, |(_, line, _)| *line);
                return Err(TurnError::unbuilt(
                    absent.area,
                    format!(
                        "{} ('{}', query.py:{line}) at the '{}' seam",
                        absent.class,
                        absent.name,
                        coordinate.as_str()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Where a policy's events go: the drive, through the public delivery
    /// boundary, like every event of the turn.
    pub(crate) struct TurnSink<'a> {
        engine: &'a QueryEngine,
        cx: &'a CallCx,
        failed: Option<TurnError>,
    }

    impl<'a> TurnSink<'a> {
        pub(crate) fn new(engine: &'a QueryEngine, cx: &'a CallCx) -> Self {
            Self {
                engine,
                cx,
                failed: None,
            }
        }

        /// What the drive reads of a body that emitted here: the turn's own
        /// error when delivering an event failed, else the body's.
        pub(crate) fn finish(mut self, ran: Result<(), PolicyStop>) -> Result<(), TurnError> {
            if let Some(failed) = self.failed.take() {
                return Err(failed);
            }
            ran.map_err(TurnError::from)
        }
    }

    impl EventSink for TurnSink<'_> {
        fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
            Box::pin(async move {
                match yield_event(self.engine, self.cx, event).await {
                    Ok(()) => Ok(()),
                    Err(TurnError::Closed) => Err(Closed),
                    Err(other) => {
                        // A projection that is not built: kept, and the
                        // policy is stopped as if the stream closed.
                        self.failed = Some(other);
                        Err(Closed)
                    }
                }
            })
        }
    }

    /// `_policy_state_change` (`query.py:928`).
    fn policy_state_change(engine: &QueryEngine, reason: &str) -> TurnEvent {
        super::policy_state_change(engine, reason)
    }

    /// `_append_answer_floor_repair_turn(engine)` (`query.py:9421`): the one
    /// bounded repair turn of the plain-stop answer floor.
    pub fn append_answer_floor_repair_turn(
        engine: &QueryEngine,
        cx: &CallCx,
    ) -> Result<(), crate::ports::PortError> {
        use crate::contracts::types::{
            Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY,
            SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR, TextBlock,
        };
        let text = engine.prompt_text(cx, "finalize_prose_gate_repair", serde_json::Map::new())?;
        let mut message = Message::new(
            MessageRole::User,
            vec![crate::contracts::types::ContentBlock::Text(TextBlock::new(
                text,
            ))],
        );
        message.metadata.insert(
            SYNTHETIC_RECOVERY_METADATA_KEY.into(),
            serde_json::Value::from(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR),
        );
        engine.with_state_host(|s| s.history.push(message));
        Ok(())
    }

    /// `_log_answer_floor_repair(engine, pointer, attempt)` (`query.py:856`):
    /// which of the two answer-floor tests fired, and what it measured.
    pub fn log_answer_floor_repair(
        engine: &QueryEngine,
        pointer: Option<&crate::runtime::turn_policies::answer_floor::PointerEvidence>,
        attempt: i64,
    ) {
        let config = engine.config();
        let rc = &config.rc;
        match pointer {
            None => tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG query.finalize_prose_gate.plain_stop_repair run={} tenant={} turn={} \
                 floor={}",
                config.run_id,
                config.tenant_id,
                engine.turn_id(),
                rc.finalize_prose_gate_min_chars
            ),
            Some((path, answer_chars, written_chars)) => tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG query.finalize_prose_gate.pointer_answer_repair run={} tenant={} \
                 turn={} attempt={}/{} answer_chars={} written_chars={} \
                 max_fraction={:.3} path={}",
                config.run_id,
                config.tenant_id,
                engine.turn_id(),
                attempt,
                rc.finalize_prose_gate_pointer_max_repair_attempts,
                answer_chars,
                written_chars,
                rc.finalize_prose_gate_pointer_max_answer_fraction,
                path
            ),
        }
    }

    /// `_log_output_token_budget_exhausted(engine, spent, budget, turn)`
    /// (`query.py:820`).
    pub fn log_output_token_budget_exhausted(
        engine: &QueryEngine,
        spent: i64,
        budget: i64,
        turn: i64,
    ) {
        let config = engine.config();
        tracing::warn!(
            target: "protocore.runtime.query",
            "DIAG query.run_output_token_budget_exhausted run={} tenant={} output_tokens={} budget={} turn={}",
            config.run_id,
            config.tenant_id,
            spent,
            budget,
            turn
        );
    }

    /// `_empty_completion_redrives_spent(engine)` (`query.py:835`): all of
    /// them when the recovery budget refuses another draw.
    pub fn empty_completion_redrives_spent(
        engine: &QueryEngine,
        cx: &CallCx,
    ) -> Result<i64, crate::ports::PortError> {
        let spent = engine.with_state_host(|s| s.per_turn.empty_completion_redrive_count);
        if !engine.recovery_budget_permits(Some(cx))? {
            return Ok(spent.max(engine.rc().empty_completion_guard_max_redrives));
        }
        Ok(spent)
    }

    /// `_charge_empty_completion_redrive(engine)` (`query.py:850`): one
    /// re-drive, and one draw of the recovery budget.
    pub fn charge_empty_completion_redrive(
        engine: &QueryEngine,
        cx: &CallCx,
    ) -> Result<(), crate::ports::PortError> {
        engine.with_state_host(|s| s.per_turn.empty_completion_redrive_count += 1);
        engine.draw_recovery_budget(
            Some(cx),
            crate::contracts::recovery::RecoveryKind::EmptyResponse,
        )?;
        Ok(())
    }

    /// The skeleton's share of `_CORE_TURN_POLICIES`.
    pub fn skeleton_core_policies(engine: &QueryEngine) -> TurnPolicyRegistry {
        let teardown_engine = engine.clone();
        let teardown = event_source(move |cx, _state, out| {
            let engine = teardown_engine.clone();
            Box::pin(async move { cancel_teardown(&engine, cx, out).await })
        });
        let e1 = engine.clone();
        let e2 = engine.clone();
        let e3 = engine.clone();
        let e4 = engine.clone();
        let e5 = engine.clone();
        let guard = EmptyCompletionGuardPolicy::new(EmptyCompletionGuardArgs {
            // `_history_has_terminal_tool_result` (`query.py:13777`).
            has_terminal_tool_result: Arc::new(move |_, _| {
                Ok(super::has_terminal_tool_result(&e1))
            }),
            has_final_answer: Arc::new(move |_, _| Ok(e2.has_final_answer())),
            redrives_spent: Arc::new(move |cx, _| empty_completion_redrives_spent(&e3, cx)),
            charge_redrive: Arc::new(move |cx, _| charge_empty_completion_redrive(&e4, cx)),
            append_redrive_nudge: {
                let engine = engine.clone();
                Arc::new(move |_, _| {
                    append_empty_completion_redrive_nudge(&engine);
                    Ok(())
                })
            },
            empty_terminal: {
                let engine = engine.clone();
                event_source(move |_, _, out| {
                    let engine = engine.clone();
                    Box::pin(async move { empty_completion_terminal(&engine, out).await })
                })
            },
            voluntary_completion: event_source(move |_, _, out| {
                let engine = e5.clone();
                Box::pin(async move {
                    for event in voluntary_completion_events(&engine)? {
                        out.emit(event).await?;
                    }
                    Ok(())
                })
            }),
            state_change: {
                let engine = engine.clone();
                Arc::new(move |_, _, reason| Ok(policy_state_change(&engine, reason)))
            },
        });
        let longfile = {
            let engine = engine.clone();
            LongFileConvergencePolicy::new(
                // `_maybe_seal_longfile_at_voluntary_finish` (`query.py:10178`).
                {
                    let engine = engine.clone();
                    event_source(move |cx, _, out| {
                        let engine = engine.clone();
                        Box::pin(async move {
                            super::terminal::maybe_seal_longfile_at_voluntary_finish(
                                &engine, cx, out,
                            )
                            .await
                        })
                    })
                },
                // `_maybe_drive_longfile_convergence` (`query.py:10310-10395`).
                long_file_drive(move |cx, _, out| {
                    let engine = engine.clone();
                    Box::pin(async move {
                        super::terminal::maybe_drive_longfile_convergence(&engine, cx, out).await
                    })
                }),
            )
        };
        let set: Vec<Arc<dyn NativeTurnPolicy>> = vec![
            Arc::new(longfile),
            Arc::new(run_ceilings(engine)),
            Arc::new(empty_model_turn(engine)),
            Arc::new(provider_failure(engine)),
            Arc::new(super::recovery::output_cap_policy(engine)),
            Arc::new(super::dispatch::truncated_tool_call_policy(engine)),
            Arc::new(CancellationPolicy::new(teardown)),
            Arc::new(guard),
            Arc::new(answer_floor(engine)),
            Arc::new(per_iteration_compaction(engine)),
            Arc::new(super::terminal::terminal_nudge_policy(engine)),
            Arc::new(terminal_tool_finish(engine)),
            Arc::new(stream_loop_guard(engine)),
        ];
        TurnPolicyRegistry::new(set).expect("the skeleton's policies are in TURN_POLICY_ORDER")
    }

    /// `StreamLoopGuardPolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13843`).
    /// The repeated-tail probe of the round is offered at `stream_settled`
    /// (`stream::strip_stream_repeat`); the identical-call count is kept on
    /// every round, as the reference keeps it.
    fn stream_loop_guard(engine: &QueryEngine) -> StreamLoopGuardPolicy {
        let (e4, e5) = (engine.clone(), engine.clone());
        // `_loop_guard_nudges_spent` / `_charge_loop_guard_nudge` /
        // `_reset_loop_guard_nudges` (`query.py:1277-1287`).
        let nudges = super::recovery::RunCount::LoopGuardNudges.counter(engine);
        let block_identical = Arc::new(
            move |_: &CallCx,
                  _: &dyn TurnState,
                  calls: &[crate::contracts::types::ToolCall],
                  nudge_index: i64| { block_identical_tools(&e4, calls, nudge_index) },
        );
        // `_policy_loop_guard_event` (`query.py:1290`).
        let guard_event = Arc::new(
            move |_: &CallCx,
                  _: &dyn TurnState,
                  kind: &str,
                  nudge_index: i64,
                  stripped_chars: i64| {
                Ok(super::policy_loop_guard_event(
                    &e5,
                    kind,
                    nudge_index,
                    stripped_chars,
                ))
            },
        );
        StreamLoopGuardPolicy::new(nudges, block_identical, guard_event)
    }

    /// `_block_identical_tools(engine, tool_calls, nudge_index)`
    /// (`query.py:1304`): count every call's fingerprint, and answer the
    /// ones past the identical-call limit with an error result.
    pub fn block_identical_tools(
        engine: &QueryEngine,
        calls: &[crate::contracts::types::ToolCall],
        nudge_index: i64,
    ) -> Result<(Vec<crate::contracts::types::ToolCall>, Vec<TurnEvent>), PortError> {
        use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolResultBlock};
        use crate::runtime::loop_guard::{
            FingerprintArguments, canonical_tool_fingerprint, identical_tool_should_block,
        };
        let rc = engine.rc();
        let mut executable = Vec::new();
        let mut events = Vec::new();
        for call in calls {
            let fingerprint = canonical_tool_fingerprint(
                &call.name,
                &FingerprintArguments::from_map(&call.arguments),
            )
            .map_err(|error| {
                let class = match error {
                    crate::json_utils::encode::EncodeError::Type(_) => "builtins.TypeError",
                    crate::json_utils::encode::EncodeError::Value(_) => "builtins.ValueError",
                };
                PortError::exception([class, "builtins.Exception"], error.to_string())
            })?;
            let blocked = engine.with_state_host(|s| {
                let seen = s
                    .identical_tool_counts
                    .iter()
                    .find(|(known, _)| *known == fingerprint)
                    .map_or(0, |(_, count)| *count);
                let prior: std::collections::BTreeMap<String, i64> =
                    [(fingerprint.clone(), seen)].into_iter().collect();
                let blocked = identical_tool_should_block(&fingerprint, &prior, &rc);
                match s
                    .identical_tool_counts
                    .iter_mut()
                    .find(|(known, _)| *known == fingerprint)
                {
                    Some((_, count)) => *count += 1,
                    None => s.identical_tool_counts.push((fingerprint.clone(), 1)),
                }
                blocked
            });
            if !blocked {
                executable.push(call.clone());
                continue;
            }
            let mut block = ToolResultBlock::new(
                call.id.clone(),
                "identical tool call blocked by loop guard; change arguments or stop repeating this call",
            );
            block.is_error = true;
            block.metadata.insert(
                "loop_guard".into(),
                serde_json::Value::from("identical_tool"),
            );
            let message = Message::new(MessageRole::Tool, vec![ContentBlock::ToolResult(block)]);
            engine.with_state_host(|s| s.history.push(message));
            events.push(turn_event(
                engine,
                EventType::ToolResult,
                super::obj(serde_json::json!({
                    "tool_call_id": call.id,
                    "success": false,
                    "is_error": true,
                    "content_blocks": [
                        {"type": "text", "text": "identical tool call blocked by loop guard"}
                    ],
                })),
            ));
            events.push(turn_event(
                engine,
                EventType::LoopGuardFired,
                super::obj(serde_json::json!({
                    "kind": "identical_tool",
                    "nudge_index": nudge_index,
                    "tool_call_id": call.id,
                    "tool_name": call.name,
                })),
            ));
        }
        Ok((executable, events))
    }

    /// `TerminalToolFinishPolicy(pair_orphans=_policy_pair_orphan_tool_calls)`
    /// of `_CORE_TURN_POLICIES` (`query.py:13842`).
    fn terminal_tool_finish(engine: &QueryEngine) -> TerminalToolFinishPolicy {
        let engine = engine.clone();
        // `_policy_pair_orphan_tool_calls` (`query.py:911`).
        TerminalToolFinishPolicy::new(Arc::new(move |_, _| {
            super::helpers::synthesize_missing_tool_results(&engine).map_err(PortError::from)
        }))
    }

    /// `PerIterationCompactionPolicy(compact=_run_compaction,
    /// protect_index=current_tool_batch_protect_index,
    /// prompt_tokens=_current_prompt_tokens)` (`query.py:13786`).
    fn per_iteration_compaction(engine: &QueryEngine) -> PerIterationCompactionPolicy {
        let compact_engine = engine.clone();
        let compact = compactor(move |cx, _state, request, out| {
            let engine = compact_engine.clone();
            Box::pin(async move {
                super::compaction_round::run_compaction_into(
                    &engine,
                    cx,
                    request.force,
                    request.reason,
                    request.protect_tail_from_index,
                    out,
                )
                .await
            })
        });
        let protect_index = Arc::new(|cx: &CallCx, engine: &dyn TurnState| {
            let messages: Vec<_> = history_messages(&engine.history(cx)?);
            Ok(
                crate::runtime::context::compaction::current_tool_batch_protect_index(&messages)
                    .map(|index| index as i64),
            )
        });
        // `_current_prompt_tokens` (`query.py:2779`).
        let tokens_engine = engine.clone();
        let prompt_tokens = Arc::new(move |_: &CallCx, _: &dyn TurnState| {
            let history = history_messages(&tokens_engine.history());
            Ok(tokens_engine
                .context_manager()
                .current_prompt_tokens(&history))
        });
        PerIterationCompactionPolicy::new(compact, protect_index, prompt_tokens)
    }

    /// The shared messages of a history, in order.
    fn history_messages(
        history: &crate::ports::history::HistorySnapshot,
    ) -> Vec<Arc<crate::contracts::types::Message>> {
        (0..history.len())
            .filter_map(|i| history.get_shared(i).cloned())
            .collect()
    }

    /// The prose gate's latches as the engine holds them.
    fn prose_gate_latches(engine: &QueryEngine) -> super::terminal::ProseGateLatches {
        engine.with_state_host(|s| super::terminal::ProseGateLatches {
            used: s.finalize_prose_gate_used,
            pointer_attempts: s.pointer_answer_repair_attempts,
        })
    }

    /// `_pointer_answer_evidence(engine)` (`query.py:9226`).
    fn pointer_evidence(
        engine: &QueryEngine,
    ) -> Option<crate::runtime::turn_policies::answer_floor::PointerEvidence> {
        let config = engine.config();
        super::terminal::pointer_answer_evidence(&engine.history(), &config).map(
            |(path, answer, written)| {
                (
                    path,
                    i64::try_from(answer).unwrap_or(i64::MAX),
                    i64::try_from(written).unwrap_or(i64::MAX),
                )
            },
        )
    }

    /// `AnswerFloorPolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13951` at 0e80b0c).
    fn answer_floor(engine: &QueryEngine) -> AnswerFloorPolicy {
        let (e1, e2, e3, e4, e5, e6, e7, e8) = (
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
        );
        AnswerFloorPolicy::new(AnswerFloorArgs {
            // `_plain_stop_answer_floor_applies` (`query.py:8930`).
            applies: Arc::new(move |cx, _| {
                Ok(super::terminal::plain_stop_answer_floor_applies(
                    &e1,
                    cx,
                    prose_gate_latches(&e1),
                )?)
            }),
            pointer: Arc::new(move |_, _| Ok(pointer_evidence(&e2))),
            // `_charge_pointer_answer_repair` (`query.py:9344`).
            charge_pointer: Arc::new(move |_, _| {
                Ok(e3.with_state_host(|s| {
                    s.pointer_answer_repair_attempts += 1;
                    s.pointer_answer_repair_attempts
                }))
            }),
            // `_release_pointer_answer_repair` (`query.py:9374`).
            release_pointer: Arc::new(move |_, _| {
                let latches = prose_gate_latches(&e4);
                if latches.pointer_attempts == 0
                    || e4.with_state_host(|s| s.pointer_answer_repair_released)
                    || !super::terminal::pointer_answer_repair_budget_spent(&e4.rc(), latches)
                {
                    return Ok(());
                }
                let Some((path, answer_chars, written_chars)) = pointer_evidence(&e4) else {
                    return Ok(());
                };
                e4.with_state_host(|s| s.pointer_answer_repair_released = true);
                let config = e4.config();
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG query.finalize_prose_gate.pointer_answer_budget_spent run={} tenant={} \
                     turn={} attempts={}/{} answer_chars={} written_chars={} path={}",
                    config.run_id,
                    config.tenant_id,
                    e4.turn_id(),
                    latches.pointer_attempts,
                    config.rc.finalize_prose_gate_pointer_max_repair_attempts,
                    answer_chars,
                    written_chars,
                    path
                );
                Ok(())
            }),
            // `_spend_short_answer_repair` (`query.py:897`).
            spend_short_answer_repair: Arc::new(move |_, _| {
                super::spend_short_answer_repair(&e5);
                Ok(())
            }),
            append_repair: Arc::new(move |cx, _| append_answer_floor_repair_turn(&e6, cx)),
            log: Arc::new(move |_, _, pointer, attempt| {
                log_answer_floor_repair(&e7, pointer, attempt);
                Ok(())
            }),
            state_change: Arc::new(move |_, _, reason| Ok(policy_state_change(&e8, reason))),
        })
    }

    /// `EmptyModelTurnPolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13747`).
    /// The reasoning traps need a round that streamed reasoning, which the
    /// skeleton's round refuses before it gets here; their primitives say so
    /// if reached.
    fn empty_model_turn(engine: &QueryEngine) -> EmptyModelTurnPolicy {
        use super::recovery::RunCount;
        let empty_rounds = {
            let mut c = RunCount::EmptyRounds.counter(engine);
            // `_charge_empty_round` (`query.py:513`) draws on the recovery
            // budget.
            c.charge = super::recovery::charge_empty_round(engine);
            c
        };
        let post_tool_nudges = RunCount::PostToolNudges.counter(engine);
        let reasoning_cut_rounds = RunCount::ReasoningCutRounds.counter(engine);
        let nudge_engine = engine.clone();
        let state_engine = engine.clone();
        EmptyModelTurnPolicy::new(EmptyModelTurnArgs {
            empty_rounds,
            reasoning_cut_rounds,
            post_tool_nudges,
            append_continue_prompt: super::recovery::append_thinking_continue_prompt(engine),
            append_post_tool_nudge: Arc::new(move |_, _| {
                append_post_tool_empty_nudge(&nudge_engine);
                Ok(())
            }),
            continue_prompt_event: super::recovery::policy_continue_prompt_event(engine),
            reasoning_cut_step: super::recovery::step_reasoning_after_cut(engine),
            reasoning_cut_restore: super::recovery::restore_reasoning_after_cut(engine),
            append_reasoning_cut_nudge: super::recovery::append_reasoning_cut_nudge(engine),
            reasoning_cut_event: super::recovery::policy_reasoning_cut_event(engine),
            enter_wind_down: super::terminal::enter_soft_stop(engine),
            wind_down_budget: super::terminal::soft_stop_turn_budget(engine),
            // `_emit_llm_terminal` (`query.py:6300`), as the other
            // policies take it.
            llm_terminal: {
                let engine = engine.clone();
                Arc::new(move |_, _, exc, kind, out| {
                    let engine = engine.clone();
                    Box::pin(async move { super::emit_llm_terminal(&engine, exc, kind, out).await })
                })
            },
            state_change: Arc::new(move |_, _, reason| {
                Ok(policy_state_change(&state_engine, reason))
            }),
            forcing_terminal_call: super::terminal::forcing_terminal_call(engine),
        })
    }

    /// `_tool_call_soft_cap(engine)` (`query.py:1132`): the run's cumulative
    /// tool-call budget, the leader's or a subagent's own.
    pub fn tool_call_soft_cap(engine: &QueryEngine) -> i64 {
        let rc = engine.rc();
        if engine.config().parent_run_id.is_some() {
            rc.subagent_tool_call_soft_cap
        } else {
            rc.leader_tool_call_soft_cap
        }
    }

    /// `_tool_call_budget_reached(engine)` (`query.py:1141`): the run has
    /// dispatched its whole cumulative tool-call budget, counted off the
    /// ledger's ordinal; a subagent's engine reads its own cap.
    pub fn tool_call_budget_reached(engine: &QueryEngine) -> bool {
        let cap = tool_call_soft_cap(engine);
        if cap <= 0 {
            return false;
        }
        engine.with_state_host(|s| s.tool_call_ledger_seq) >= cap
    }

    /// `_tool_calls_left_in_budget(engine)` (`query.py:1156`): how many more
    /// calls the run's budget admits, or `None` for no bound.
    ///
    /// Unbounded when the budget is off, when the wind-down is switched off
    /// (the cap then withdraws nothing), and while a wind-down is already in
    /// force: its surface holds the terminal tool alone, and that call has to
    /// be admitted however many were made before it.
    pub fn tool_calls_left_in_budget(engine: &QueryEngine) -> Option<i64> {
        let cap = tool_call_soft_cap(engine);
        if cap <= 0
            || !crate::runtime::soft_stop::is_enabled(&engine.rc())
            || crate::runtime::soft_stop::is_armed(engine)
        {
            return None;
        }
        let spent = engine.with_state_host(|s| s.tool_call_ledger_seq);
        Some(cap.saturating_sub(spent).max(0))
    }

    /// `_emit_tool_precondition_terminal(engine)` (`query.py:8759`): the
    /// run asked for a tool before its answer and the attempts are spent;
    /// `state_changed -> error -> message_stop`, the run FAILED.
    pub async fn tool_precondition_terminal(
        engine: &QueryEngine,
        out: &mut dyn EventSink,
    ) -> Result<(), PolicyStop> {
        use crate::runtime::loop_state::LoopState;
        super::helpers::synthesize_missing_tool_results(engine).map_err(PolicyStop::from)?;
        let from = engine.state();
        let reason = "tool_precondition_unsatisfied";
        let message = crate::runtime::run_tool_preconditions::failure_message(engine)?;
        engine
            .transition_to(LoopState::Failed)
            .map_err(PolicyStop::from)?;
        let events = [
            turn_event(
                engine,
                EventType::StateChanged,
                super::obj(serde_json::json!({
                    "from": from.as_str(),
                    "to": LoopState::Failed.as_str(),
                    "reason": reason,
                })),
            ),
            turn_event(
                engine,
                EventType::Error,
                super::obj(serde_json::json!({"kind": reason, "message": message})),
            ),
            turn_event(
                engine,
                EventType::MessageStop,
                super::obj(serde_json::json!({
                    "turn_id": engine.turn_id(),
                    "stop_reason": crate::contracts::types::StopReason::Error.as_str(),
                })),
            ),
        ];
        for event in events {
            out.emit(event).await?;
        }
        Ok(())
    }

    /// `RunCeilingsPolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13730`):
    /// the cumulative tool-call budget, the output-token budget, an
    /// exhausted run precondition, the turn cap and the wall clock, all
    /// through the one wind-down.
    fn run_ceilings(engine: &QueryEngine) -> RunCeilingsPolicy {
        use crate::runtime::loop_state::LoopState;
        let (e1, e2, e3, e4, e5, e6) = (
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
        );
        let (e7, e8, e9, e10, e11) = (
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
        );
        RunCeilingsPolicy::new(RunCeilingsArgs {
            tool_call_budget_reached: Arc::new(move |_, _| Ok(tool_call_budget_reached(&e1))),
            deadline_reached: Arc::new(move |_, _| {
                Ok(super::recovery::terminal_deadline_reached(&e2))
            }),
            // `_history_has_terminal_tool_result` (`query.py:7752`).
            has_terminal_tool_result: Arc::new(move |_, _| {
                Ok(super::terminal::history_has_terminal_tool_result(
                    &e3.history(),
                    e3.config().expected_terminal_tool.as_deref(),
                ))
            }),
            // `run_has_final_answer` (`query.py:8652`).
            has_final_answer: Arc::new(move |_, _| Ok(e4.has_final_answer())),
            enter_wind_down: super::terminal::enter_soft_stop(engine),
            wind_down_budget: super::terminal::soft_stop_turn_budget(engine),
            llm_terminal: Arc::new(move |_, _, exc, kind, out| {
                let engine = e5.clone();
                Box::pin(async move { super::emit_llm_terminal(&engine, exc, kind, out).await })
            }),
            // `_preconditions.is_exhausted` (`run_tool_preconditions.py:192`).
            precondition_exhausted: Arc::new(move |_, _| {
                Ok(crate::runtime::run_tool_preconditions::is_exhausted(&e6)?)
            }),
            precondition_terminal: event_source(move |_, _, out| {
                let engine = e7.clone();
                Box::pin(async move { tool_precondition_terminal(&engine, out).await })
            }),
            // `_soft_stop.is_armed` / `_soft_stop.finalize` (`soft_stop.py`).
            wind_down_armed: Arc::new(move |_, _| Ok(crate::runtime::soft_stop::is_armed(&e8))),
            wind_down_finalize: Arc::new(move |_, _| Ok(crate::runtime::soft_stop::finalize(&e9))),
            // `_policy_pair_orphan_tool_calls` (`query.py:911`).
            pair_orphans: Arc::new(move |_, _| {
                super::helpers::synthesize_missing_tool_results(&e10).map_err(PortError::from)
            }),
            // `_emit_state_change(engine, from, to, reason=...)` (`query.py:3165`).
            transition_event: {
                let engine = engine.clone();
                Arc::new(move |_, _, from: LoopState, to: LoopState, reason| {
                    Ok(turn_event(
                        &engine,
                        EventType::StateChanged,
                        super::obj(serde_json::json!({
                            "from": from.as_str(),
                            "to": to.as_str(),
                            "reason": reason,
                        })),
                    ))
                })
            },
            // `_policy_message_stop(engine, stop_reason)` (`query.py:902`).
            message_stop: {
                let engine = engine.clone();
                Arc::new(move |_, _, stop_reason| {
                    Ok(super::policy_message_stop(&engine, stop_reason))
                })
            },
            log_output_budget_exhausted: Arc::new(move |_, _, spent, budget, turn| {
                log_output_token_budget_exhausted(&e11, spent, budget, turn);
                Ok(())
            }),
        })
    }

    /// `ProviderFailurePolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13852`).
    /// The crash path (anything outside the `LLMError` family) and the
    /// terminal are the skeleton's; a chain advance with a chain wired, a
    /// retry in place, a wind-down, the context-overflow recovery and the
    /// preserved-answer finish are the stream area's and say so if reached.
    fn provider_failure(engine: &QueryEngine) -> ProviderFailurePolicy {
        use crate::runtime::turn_policies::provider_failure::ErrorLogger;
        let logger = |engine: QueryEngine, name: &'static str, traceback: bool| -> ErrorLogger {
            Arc::new(move |_, _, exc| {
                super::policy_log_stream_error(&engine, name, exc, traceback);
                Ok(())
            })
        };
        let (e1, e2, e3) = (engine.clone(), engine.clone(), engine.clone());
        ProviderFailurePolicy::new(ProviderFailureArgs {
            advance_chain: super::recovery::advance_provider_chain(engine),
            context_overflow: super::recovery::handle_context_window_exceeded(engine),
            has_preserved_answer: {
                let engine = engine.clone();
                Arc::new(move |_, _| preserve_completed_answer_on_stream_error(&engine))
            },
            // `_history_has_terminal_tool_result` (`query.py:13856`).
            has_terminal_tool_result: Arc::new(move |_, _| {
                Ok(super::has_terminal_tool_result(&e1))
            }),
            has_final_answer: Arc::new(move |_, _| Ok(e2.has_final_answer())),
            produced_output: {
                let engine = engine.clone();
                Arc::new(move |_, _| Ok(run_produced_output(&engine)))
            },
            preserved_finish: super::terminal::complete_run_on_preserved_answer(engine),
            wind_down: super::terminal::enter_soft_stop(engine),
            wind_down_budget: super::terminal::soft_stop_turn_budget(engine),
            llm_terminal: Arc::new(move |_, _, exc, kind, out| {
                let engine = e3.clone();
                Box::pin(async move { super::emit_llm_terminal(&engine, exc, kind, out).await })
            }),
            fallback_event: super::recovery::policy_fallback_event(engine),
            retry_event: super::recovery::policy_transient_retry_event(engine),
            // `_policy_commit_usage` (`query.py:546`) over `commit_usage`
            // (`correctness_bind.py:22`), which does nothing while the usage
            // ledger is off; the native engine keeps no usage rows yet.
            commit_usage: {
                let engine = engine.clone();
                Arc::new(move |cx, _, kind, input, output, success| {
                    super::policy_commit_usage(&engine, cx, kind, input, output, success)
                        .map_err(crate::ports::PortError::from)
                })
            },
            backoff: Arc::new(super::recovery::transient_retry_backoff_seconds),
            may_retry: super::recovery::transient_retry_permitted(engine),
            await_backoff: super::recovery::await_transient_retry_backoff(engine),
            retries: super::recovery::RunCount::TransientRetries.counter(engine),
            log_crash: logger(engine.clone(), "query.stream_crashed", true),
            log_failure: logger(engine.clone(), "query.stream_failed", false),
            store_stream_error: {
                let engine = engine.clone();
                Arc::new(move |exc, kind| {
                    engine.with_state_host(|s| s.stored_stream_error = Some((exc, kind)))
                })
            },
            error_reader: Arc::new(crate::runtime::loop_strategies::llm_error_of),
            model_changed_event: Some(super::recovery::model_changed_event(engine)),
            current_rung: Some(super::recovery::current_chain_rung(engine)),
            draw_retry: Some(super::recovery::draw_transient_retry(engine)),
        })
    }

    /// `_this_round_messages` (`query.py:7630`): the history after the last
    /// genuine user message.
    fn this_round_messages(
        history: &crate::ports::history::HistorySnapshot,
    ) -> Vec<&crate::contracts::types::Message> {
        let messages: Vec<&crate::contracts::types::Message> = history.iter().collect();
        this_round_of(&messages)
    }

    /// [`this_round_messages`] over any history in order.
    fn this_round_of<'m>(
        history: &[&'m crate::contracts::types::Message],
    ) -> Vec<&'m crate::contracts::types::Message> {
        history[super::this_round_start(history.iter().copied())..].to_vec()
    }

    /// `_run_produced_output` (`query.py:7662`).
    pub fn run_produced_output(engine: &QueryEngine) -> bool {
        let history = engine.history();
        let messages: Vec<&crate::contracts::types::Message> = history.iter().collect();
        produced_output_in(&messages)
    }

    /// `_run_produced_output` over a history the caller holds (an object
    /// whose `history` is a plain list).
    pub fn produced_output_in(history: &[&crate::contracts::types::Message]) -> bool {
        use crate::contracts::types::{COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, MessageRole};
        for message in this_round_of(history) {
            if message.role == MessageRole::Tool {
                return true;
            }
            if message.metadata.get(COMPACTION_SUMMARY_METADATA_KEY)
                == Some(&serde_json::Value::Bool(true))
            {
                return true;
            }
            if message.role != MessageRole::Assistant {
                continue;
            }
            for block in &message.content_blocks {
                match block {
                    ContentBlock::ToolUse(_) => return true,
                    ContentBlock::Text(t)
                        if !crate::runtime::query_engine::history::py_blank(&t.text) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// `_preserve_completed_answer_on_stream_error` (`query.py:8478`).
    pub fn preserve_completed_answer_on_stream_error(
        engine: &QueryEngine,
    ) -> Result<bool, crate::ports::PortError> {
        use crate::contracts::types::{
            ContentBlock, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
            SYNTHETIC_RECOVERY_METADATA_KEY,
        };
        let rc = engine.rc();
        if !rc.preserve_completed_answer_on_stream_error {
            return Ok(false);
        }
        let floor = rc.finalize_prose_gate_min_chars.max(1) as usize;
        let history = engine.history();
        let answered_in_round = this_round_messages(&history).into_iter().any(|m| {
            let synthetic = m
                .metadata
                .get(SYNTHETIC_RECOVERY_METADATA_KEY)
                .is_some_and(|v| {
                    !matches!(v, serde_json::Value::Null | serde_json::Value::Bool(false))
                        && v != ""
                });
            m.role == MessageRole::Assistant
                && !synthetic
                && m.metadata.get(PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY)
                    != Some(&serde_json::Value::Bool(true))
                && m.content_blocks.iter().any(|b| {
                    matches!(b, ContentBlock::Text(t) if t.text.trim().chars().count() >= floor)
                })
        });
        if !answered_in_round {
            return Ok(false);
        }
        super::terminal::has_visible_assistant_prose_after_work(engine)
    }

    /// `_append_empty_completion_redrive_nudge` (`query.py:8671`).
    pub fn append_empty_completion_redrive_nudge(engine: &QueryEngine) {
        use crate::contracts::types::{Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY};
        let rc = engine.rc();
        let marker = serde_json::Value::from(SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE);
        let mut assistant = Message::text_message(
            MessageRole::Assistant,
            rc.post_tool_empty_nudge_assistant_text.clone(),
        );
        assistant
            .metadata
            .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), marker.clone());
        let mut user = Message::text_message(MessageRole::User, rc.continue_prompt_text.clone());
        user.metadata
            .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), marker);
        engine.with_state_host(|s| {
            s.history.push(assistant);
            s.history.push(user);
        });
    }

    /// `_emit_empty_completion_terminal` (`query.py:8710`).
    pub async fn empty_completion_terminal(
        engine: &QueryEngine,
        out: &mut dyn EventSink,
    ) -> Result<(), PolicyStop> {
        super::helpers::synthesize_missing_tool_results(engine).map_err(PolicyStop::from)?;
        let from = engine.state();
        let reason = "no_answer_empty_completion";
        engine
            .transition_to(crate::runtime::loop_state::LoopState::Failed)
            .map_err(PolicyStop::from)?;
        out.emit(super::state_change(
            engine,
            from,
            crate::runtime::loop_state::LoopState::Failed,
            reason,
        ))
        .await?;
        out.emit(turn_event(
            engine,
            EventType::Error,
            super::obj(serde_json::json!({
                "kind": reason,
                "message": "assistant ended the turn with no visible answer, no tool call and no reasoning, and the run produced no answer",
            })),
        ))
        .await?;
        out.emit(turn_event(
            engine,
            EventType::MessageStop,
            super::obj(serde_json::json!({
                "turn_id": engine.turn_id(),
                "stop_reason": crate::contracts::types::StopReason::Error.as_str(),
            })),
        ))
        .await?;
        Ok(())
    }

    /// `_append_post_tool_empty_nudge` (`query.py:463`).
    pub fn append_post_tool_empty_nudge(engine: &QueryEngine) {
        use crate::contracts::types::{Message, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY};
        let rc = engine.rc();
        let marker = serde_json::Value::from(SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE);
        let mut assistant = Message::text_message(
            MessageRole::Assistant,
            rc.post_tool_empty_nudge_assistant_text.clone(),
        );
        assistant
            .metadata
            .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), marker.clone());
        let mut user = Message::text_message(
            MessageRole::User,
            rc.post_tool_empty_nudge_user_text.clone(),
        );
        user.metadata
            .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), marker);
        engine.with_state_host(|s| {
            s.history.push(assistant);
            s.history.push(user);
        });
    }

    /// `_emit_dispatch_cancel_teardown` (`query.py:3191`).
    pub async fn cancel_teardown(
        engine: &QueryEngine,
        _cx: &CallCx,
        out: &mut dyn EventSink,
    ) -> Result<(), PolicyStop> {
        super::helpers::synthesize_missing_tool_results(engine).map_err(PolicyStop::from)?;
        let from = engine.state();
        engine
            .transition_to(crate::runtime::loop_state::LoopState::Cancelled)
            .map_err(PolicyStop::from)?;
        out.emit(super::state_change(
            engine,
            from,
            crate::runtime::loop_state::LoopState::Cancelled,
            "stop_requested",
        ))
        .await?;
        let stop = turn_event(
            engine,
            EventType::MessageStop,
            super::obj(serde_json::json!({
                "turn_id": engine.turn_id(),
                "stop_reason": crate::contracts::types::StopReason::Cancelled.as_str(),
            })),
        );
        out.emit(stop).await?;
        Ok(())
    }

    /// `_effective_policies(engine)` (`query.py:1003`): the core's set with
    /// the engine's `turn_policies` substituted in by name.
    pub fn effective_policies(
        engine: &QueryEngine,
        cx: &CallCx,
    ) -> Result<TurnPolicyRegistry, TurnError> {
        let core = match engine.seams().core_policies.clone() {
            Some(core) => (*core).clone(),
            None => skeleton_core_policies(engine),
        };
        let mut installed: Vec<Arc<dyn crate::ports::policy::TurnPolicy>> = Vec::new();
        if let Some(host) = engine.host() {
            installed.extend(host.modified_core_policies()?);
        }
        let own = cx.ports().turn_policies.clone();
        for policy in own.iter() {
            // What the engine installs outranks the core's own object of the
            // same name that the host changed.
            let name = policy.name(cx)?;
            installed.retain(|kept| kept.name(cx).is_ok_and(|kept| kept != name));
            installed.push(policy.clone());
        }
        if installed.is_empty() {
            return Ok(core);
        }
        let mut host: Vec<Arc<dyn NativeTurnPolicy>> = Vec::new();
        for policy in installed.iter() {
            host.push(Arc::new(HostTurnPolicy::connect(cx, policy.clone())?));
        }
        let host = TurnPolicyRegistry::new(host).map_err(|e| {
            TurnError::Port(PortError::exception(
                ["builtins.ValueError", "builtins.Exception"],
                e.to_string(),
            ))
        })?;
        Ok(core.merged_with(&host))
    }

    /// `turn = _turn_at(engine, flags, coordinate, ...)`; `async for evt in
    /// policies.apply(turn): yield evt`. Returns what the policies decided.
    pub async fn consult(
        engine: &QueryEngine,
        cx: &CallCx,
        policies: &TurnPolicyRegistry,
        flags: &TurnFlagsCell,
        coordinate: TurnCoordinate,
        fill: impl FnOnce(&mut TurnContext),
    ) -> Result<crate::contracts::turn_policy::TurnPolicyOutcome, TurnError> {
        refuse_not_built(engine, policies, coordinate)?;
        if policies.at(coordinate).is_empty() {
            return Ok(crate::contracts::turn_policy::TurnPolicyOutcome::default());
        }
        let state: Arc<dyn TurnState> = engine.turn_state();
        let mut turn = TurnContext::new(state, flags.clone(), coordinate);
        fill(&mut turn);
        let mut sink = TurnSink::new(engine, cx);
        let result = policies.apply(cx, &mut turn, &mut sink).await;
        sink.finish(result)?;
        Ok(turn.outcome.snapshot())
    }
}
