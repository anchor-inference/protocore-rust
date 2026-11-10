// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the frame of a turn.
//!
//! [`drive_run`] is what `QueryEngine.run` does after its admission
//! (`query_engine.py:2092-2109`): the turn-start snapshot, `driving_turn`
//! (`:2112-2151`) around `_query_raw` (`query.py:2336`) around `_drive_turn`
//! (`query.py:2368-2754`), each event projected through
//! `_project_public_turn_event` (`query_engine.py:2193`) on its way out.
//!
//! The skeleton carries the path of a turn that answers in text without
//! tools, step by step as `_drive_turn` takes it. Every step a turn of that
//! shape passes through is here; a step whose reference is a no-op for such
//! a turn is a guard: it checks the condition under which the reference does
//! nothing, and when the condition does not hold it raises
//! [`TurnError::Unbuilt`] naming the area that ports the step, instead of
//! answering differently. The assistant round itself
//! (`_stream_one_assistant_message`, `query.py:3559`) is the stream area's;
//! [`text_round`] is the skeleton's own round for a text answer, with the
//! same guards.
//!
//! Cancellation (§2.4): every await of a port is cancellable on the drive's
//! signal; a cancellation is `TurnError::Cancelled`, which passes through
//! every frame with `?` and runs only the `finally` part of `driving_turn`
//! (the closing snapshot) — no `run_finalize`, no state change, no event.

pub mod background;
pub mod compaction_round;
pub mod dispatch;
pub mod helpers;
pub mod recovery;
pub mod request;
pub mod resume;
pub mod skills;
pub mod stream;
pub mod terminal;

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::contracts::hooks::HookAction;
use crate::contracts::llm::{LLMRequest, ProviderDeltaKind};
use crate::contracts::middleware::LifecycleOutcome;
use crate::contracts::turn_policy::{TurnCoordinate, TurnDirective, TurnFlags, TurnFlagsCell};
use crate::contracts::types::{
    ContentBlock, Event, HookEvent, Message, MessageRole, StopReason, TextBlock, Timestamp,
};
use crate::exec::cancel::cancellable_task;
use crate::exec::timeout::{Timed, timeout_task};
use crate::ports::drive::{CallCx, TurnScope};
use crate::ports::history::HistorySnapshot;
use crate::ports::llm::StreamItem;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::context::compaction::estimate::estimate_history_tokens_both;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::loop_state::LoopState;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::request_budget::{
    estimate_request_prompt_tokens_from, fit_request_to_prompt_tokens, near_limit,
};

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
/// to the consumer, lockstep.
pub async fn yield_event(
    engine: &QueryEngine,
    cx: &CallCx,
    event: TurnEvent,
) -> Result<(), TurnError> {
    for projected in project_public_turn_event(engine, event)? {
        cx.emit(projected).await?;
    }
    Ok(())
}

/// `_project_public_turn_event` (`query_engine.py:2193-2262`) for a run
/// whose candidate delivery is not gated: the terminal `message_stop` is
/// stamped with the run's outcome, everything passes. A gated run is the
/// candidate-delivery area's.
pub fn project_public_turn_event(
    engine: &QueryEngine,
    event: TurnEvent,
) -> Result<Vec<TurnEvent>, TurnError> {
    if engine.config().verification_delivery
        == Some(crate::contracts::evidence::VerificationDelivery::Gated)
    {
        return Err(TurnError::unbuilt(
            "dispatch",
            "_project_public_turn_event of a gated candidate delivery",
        ));
    }
    let event = if event.kind == EventType::MessageStop {
        stamp_run_outcome(engine, event)
    } else {
        event
    };
    Ok(vec![event])
}

/// `_stamp_run_outcome` (`query_engine.py:2264-2307`) and `_run_outcome`
/// (`:2309-2331`) for a run with no wind-down (`soft_stop.cause` is `None`
/// until the soft-stop area builds it), no queued input (`leftover_queued_ids`
/// empty until the live-control area builds it) and no recorded cause.
pub fn stamp_run_outcome(engine: &QueryEngine, mut event: TurnEvent) -> TurnEvent {
    use crate::contracts::outcome::{RunCause, RunOutcome};
    let stop_reason = event.payload.get("stop_reason").cloned();
    if stop_reason.as_ref().and_then(Value::as_str) == Some(StopReason::ToolUse.as_str()) {
        return event;
    }
    let state = engine.state();
    let reason = stop_reason.as_ref().and_then(Value::as_str);
    let (outcome, cause) =
        if reason == Some(StopReason::Cancelled.as_str()) || state == LoopState::Cancelled {
            (
                RunOutcome::Stopped,
                Some(RunCause::new(StopReason::Cancelled.as_str())),
            )
        } else if reason == Some(StopReason::Error.as_str()) || state == LoopState::Failed {
            let recorded = engine.with_state_host(|s| s.run_cause.clone());
            (
                RunOutcome::Failed,
                Some(recorded.unwrap_or_else(|| RunCause::new(StopReason::Error.as_str()))),
            )
        } else {
            (RunOutcome::Completed, None)
        };
    // `recoverable_after(outcome, cause, self.recovery_budget, rc)`: the
    // budget is minted here if nothing minted it yet.
    let budget = engine.ensure_recovery_budget();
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
    payload.insert("outcome".into(), Value::from(outcome.as_str()));
    payload.insert(
        "cause".into(),
        cause.map_or(Value::Null, |c| {
            serde_json::to_value(c).unwrap_or(Value::Null)
        }),
    );
    payload.insert("leftover_queued".into(), Value::Array(Vec::new()));
    payload.insert(
        "recoverable_after".into(),
        recoverable.map_or(Value::Null, Value::from),
    );
    event
}

/// `_normalise_finish_reason(value)` (`runtime/llm/delta_bridge.py`).
fn normalise_finish_reason(value: &str) -> &'static str {
    match value {
        "stop" | "end_turn" => "stop",
        "tool_use" | "tool_call" => "tool_use",
        "length" | "max_tokens" | "max_output_tokens" => "length",
        "content_filter" | "filter" => "content_filter",
        _ => "stop",
    }
}

/// The native `_persist_snapshot` (`query_engine.py:4274-4318`), or the
/// host's replacement of it.
pub async fn persist_snapshot(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    if let Some(host) = engine.host()
        && let Some(call) = host.persist_snapshot(cx)
    {
        return Ok(cancellable_task(cx.cancel(), call).await??);
    }
    let Some(source) = engine.seams().snapshot.clone() else {
        return Err(TurnError::unbuilt("resume", "engine.snapshot()"));
    };
    let snapshot = source.snapshot_with(cx, engine)?;
    let config = engine.config();
    let event = Event {
        id: crate::runtime::events::envelope::new_event_id(),
        run_id: config.run_id.clone(),
        name: "state_snapshot".into(),
        payload: engine.snapshot_payload(snapshot),
        created_at: Timestamp::now_utc(),
    };
    let events = cx.ports().events.clone();
    Ok(cancellable_task(cx.cancel(), events.emit(cx, event)).await??)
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
    // `if self.is_terminal: soft_stop.leave(self)`: a wind-down only the
    // soft-stop area can enter; nothing to leave until it is built.
    persist_snapshot(engine, cx).await?;
    retire_own_background_work(engine, cx).await?;
    body
}

/// `retire_own_background_work` (`query_engine.py:2153-2191`) under
/// `asyncio.shield`.
async fn retire_own_background_work(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    let config = engine.config();
    let scope = config.work_session_id.as_str();
    let pool = cx.ports().background_pool.clone();
    if scope.is_empty() || scope == config.session_id || pool.is_none() {
        return Ok(());
    }
    if !engine.is_terminal() {
        return Ok(());
    }
    Err(TurnError::unbuilt(
        "integration",
        "shield(retire_own_background_work()) with a work scope of the run's own",
    ))
}

/// `fire_lifecycle(engine, point, payload)` (`runtime/correctness_bind.py:69`)
/// while no registration is live: the payload back, no event.
async fn fire_lifecycle(
    engine: &QueryEngine,
    cx: &CallCx,
    point: HookEvent,
    payload: Map<String, Value>,
) -> Result<(LifecycleOutcome, Option<TurnEvent>), TurnError> {
    let registry = cx.ports().lifecycle_hooks.clone();
    let live = registry.filter(|_| engine.rc().typed_hooks_enabled);
    if let Some(registry) = live
        && !registry.registrations(cx, Some(&point))?.is_empty()
    {
        return Err(TurnError::unbuilt(
            "policies",
            format!(
                "fire_lifecycle at {} with live registrations",
                point.as_str()
            ),
        ));
    }
    Ok((
        LifecycleOutcome {
            payload,
            ..LifecycleOutcome::default()
        },
        None,
    ))
}

/// `_query_raw` (`query.py:2336-2365`): `run_finalize` however the turn
/// ended — except by a cancellation, a close or another `BaseException`,
/// which `except Exception` does not catch.
pub async fn query_raw(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let result = drive_turn(engine, cx).await;
    let error = match result {
        Ok(()) => None,
        Err(e) if e.is_exception() => Some(e),
        Err(e) => return Err(e),
    };
    let mut payload = Map::new();
    payload.insert("run_id".into(), Value::from(engine.config().run_id.clone()));
    payload.insert("state".into(), Value::from(engine.state().as_str()));
    payload.insert(
        "error".into(),
        error
            .as_ref()
            .map_or(Value::Null, |e| Value::from(e.to_string())),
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
fn state_change(engine: &QueryEngine, from: LoopState, to: LoopState, reason: &str) -> TurnEvent {
    turn_event(
        engine,
        EventType::StateChanged,
        obj(json!({"from": from.as_str(), "to": to.as_str(), "reason": reason})),
    )
}

/// Whether the history carries a `tool_use` no result answers — the case
/// `_synthesize_missing_tool_results` (`query.py`) writes into.
fn has_dangling_tool_use(history: &HistorySnapshot) -> bool {
    let mut settled = std::collections::HashSet::new();
    for m in history.iter() {
        for b in &m.content_blocks {
            if let ContentBlock::ToolResult(r) = b {
                settled.insert(r.tool_call_id.clone());
            }
        }
    }
    history.iter().any(|m| {
        m.content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolUse(u) if !settled.contains(&u.tool_call_id)))
    })
}

/// Whether a host error is the wheel's `UnbuiltError`: a part of the
/// facade not translated yet. Never isolated as an ordinary failure of the
/// host, so a stand-in cannot pass for a hook or a store that answered.
pub fn is_unbuilt(error: &crate::ports::PortError) -> bool {
    error.is_instance("protocore._rs.UnbuiltError")
}

/// Whether any message carries a tool result
/// (`_history_has_terminal_tool_result` is false without one).
pub fn has_tool_result(history: &HistorySnapshot) -> bool {
    history.iter().any(|m| {
        m.content_blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult(_)))
    })
}

/// `_synthesize_missing_tool_results(engine.history, …)` as a guard.
fn synthesize_missing_tool_results(engine: &QueryEngine) -> Result<(), TurnError> {
    if has_dangling_tool_use(&engine.history()) {
        return Err(TurnError::unbuilt(
            "dispatch",
            "_synthesize_missing_tool_results over a dangling tool_use",
        ));
    }
    Ok(())
}

/// `commit_usage(engine, kind=…)` (`correctness_bind.py:22`) while the usage
/// ledger is off: no row, no event.
fn commit_usage(engine: &QueryEngine) -> Result<Option<TurnEvent>, TurnError> {
    if engine.rc().usage_ledger_enabled {
        return Err(TurnError::unbuilt(
            "policies",
            "commit_usage with usage_ledger_enabled",
        ));
    }
    Ok(None)
}

/// The guards of the steps before `run_start` that do nothing for a run
/// without a tool outcome store, intents, rules and a history store.
fn guard_turn_start_steps(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    let ports = cx.ports();
    if ports.tool_outcome_store.is_some() {
        return Err(TurnError::unbuilt(
            "dispatch",
            "_replay_recorded_tool_outcomes / _discard_answered_tool_outcomes with a tool outcome store",
        ));
    }
    if let Some(host) = engine.host()
        && (host.has_attr("persist_history_delta") || host.has_attr("persist_session_history"))
    {
        return Err(TurnError::unbuilt(
            "integration",
            "persist_history(engine) with a session history store attached",
        ));
    }
    if engine.rc().rules_discovery_enabled {
        return Err(TurnError::unbuilt("resume", "_populate_discovered_rules"));
    }
    Ok(())
}

/// The cancel terminal of a stop (`query.py:2380-2431`, `:2720-2750`).
async fn cancel_terminal(
    engine: &QueryEngine,
    cx: &CallCx,
    reason: &str,
    with_usage: bool,
) -> Result<(), TurnError> {
    synthesize_missing_tool_results(engine)?;
    // `restore_queued_items` / `_persist_live_control`: the live-control
    // area's; a run without it has nothing queued.
    if with_usage && let Some(evt) = commit_usage(engine)? {
        yield_event(engine, cx, evt).await?;
    }
    let from = engine.state();
    let changed = state_change(engine, from, LoopState::Cancelled, reason);
    if reason == "stop_before_start" {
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
            "restored_queue_text": "",
            "restored_queue_items": [],
        })),
    );
    yield_event(engine, cx, stop).await
}

/// `_drive_turn` (`query.py:2368-2754`).
pub async fn drive_turn(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    // 1. Stop check.
    if engine.stop_requested() {
        guard_turn_start_steps(engine, cx)?;
        return cancel_terminal(engine, cx, "stop_before_start", true).await;
    }
    // PENDING -> RUNNING.
    if engine.state() == LoopState::Pending {
        engine.transition_to(LoopState::Running)?;
        let evt = turn_event(
            engine,
            EventType::StateChanged,
            obj(json!({"from": LoopState::Pending.as_str(), "to": LoopState::Running.as_str()})),
        );
        yield_event(engine, cx, evt).await?;
    }
    if engine.with_state(cx, |s| s.restored_model_change.is_some()) {
        return Err(TurnError::unbuilt(
            "resume",
            "_model_changed_event after a restore",
        ));
    }
    engine.with_state(cx, |s| {
        s.reset_block_idx();
        s.total_usage.reset_turn();
    });
    guard_turn_start_steps(engine, cx)?;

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

    let latest = engine.latest_user_message();
    if rc.compaction_manual_enabled
        && latest
            .as_ref()
            .is_some_and(|m| m.text().trim_start().starts_with("/compact"))
    {
        return Err(TurnError::unbuilt(
            "context-manager",
            "the manual /compact checkpoint",
        ));
    }

    // 2. Compaction check, on one estimate of the history.
    let snapshot = engine.history();
    let estimate = engine.estimate_history(&snapshot);
    let history = request::shared_messages(&snapshot);
    let budgets = derive_budgets(&rc);
    if rc.exact_token_count_enabled
        && !history.is_empty()
        && near_limit(estimate.calibrated, budgets.compaction_trigger_tokens, &rc)
        && cx.ports().llm.request_token_counter().is_some()
    {
        return Err(TurnError::unbuilt(
            "context-manager",
            "_calibrate_near_compaction_trigger with a provider that counts requests",
        ));
    }
    let emergency = rc.compaction_emergency_proactive_enabled
        && estimate.calibrated > budgets.compaction_emergency_tokens;
    if emergency || estimate.calibrated > budgets.compaction_trigger_tokens {
        return Err(TurnError::unbuilt(
            "context-manager",
            "_run_compaction at turn start",
        ));
    }

    // 3. UserPromptSubmit hook.
    let message = latest.as_ref().map_or(Value::Null, |m| {
        serde_json::to_value(&**m).unwrap_or(Value::Null)
    });
    let payload = obj(json!({
        "run_id": config.run_id,
        "tenant_id": config.tenant_id,
        "message": message,
    }));
    let hooks = cx.ports().hooks.clone();
    let hook_result = match cancellable_task(
        cx.cancel(),
        hooks.invoke(cx, HookEvent::UserPromptSubmit, payload, &config.tenant_id),
    )
    .await?
    {
        Ok(result) => result,
        Err(e @ crate::ports::PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: "protocore.runtime.query",
                "hook invoke raised for event={}; isolating",
                HookEvent::UserPromptSubmit.as_str()
            );
            crate::contracts::hooks::HookResult {
                action: HookAction::Allow,
                reason: "hook dispatch failed".into(),
                ..Default::default()
            }
        }
        Err(other) => return Err(other.into()),
    };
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
        synthesize_missing_tool_results(engine)?;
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

    if config.reasoning_effort_classifier.is_some() {
        return Err(TurnError::unbuilt("policies", "_classify_reasoning_effort"));
    }

    // 4. Context bundle: the skeleton's, for a run without tools, skills,
    // rules or anything the outbound view rewrites.
    guard_context_inputs(engine, cx)?;
    let catalogue = run_catalogue_blocks(engine, cx).await?;
    if !catalogue.is_empty() {
        return Err(TurnError::unbuilt(
            "resume",
            "a run catalogue block in the system prompt",
        ));
    }
    build_tool_surface(engine, cx)?;
    engine.with_state(cx, |s| s.begin_wire_round());
    if config.run_mode != "direct" {
        return Err(TurnError::unbuilt(
            "policies",
            "the deep loop strategy's prepare_turn",
        ));
    }

    // 5-9. One assistant message (`_stream_one_assistant_message`).
    let policies = policies::effective_policies(engine, cx)?;
    let flags = TurnFlagsCell::new(TurnFlags::default());
    for seam in [TurnCoordinate::TurnStart, TurnCoordinate::TurnBudget] {
        let directive = policies::consult(engine, cx, &policies, &flags, seam, |_| {}).await?;
        if directive != TurnDirective::Proceed {
            return Err(TurnError::unbuilt(
                "policies",
                format!("{seam:?} answered {directive:?}"),
            ));
        }
    }
    engine.with_state(cx, |s| s.stored_stream_error = None);
    let (text, finish) = match text_round(engine, cx, &history, &estimate).await? {
        Round::Done { text, finish } => (text, finish),
        Round::Failed { error, text } => {
            return stream_failed(engine, cx, &policies, &flags, error, text).await;
        }
    };
    // `stream_result.finish_reason or ""` of the seams.
    let finish_reason = finish.clone().unwrap_or_default();
    // The `output_truncated` seam (`query.py:3851`): a round without a finish
    // and without calls is a cut one, resumed by `OutputCapRecoveryPolicy`
    // unless the run was stopped (`turn_policies/output_cap.py:180-200`).
    // The policy and the restart it asks for are the stream area's.
    if finish.is_none() && !engine.stop_requested() {
        return Err(TurnError::unbuilt(
            "stream",
            "OutputCapRecoveryPolicy over a round that ended without a finish",
        ));
    }
    if !crate::runtime::query_engine::history::py_blank(&text) {
        // The provider answered with something to act on, which ends the
        // recovery stretch (`query.py:3913-3917`).
        engine.settle_recovery_budget();
    }
    let settled = policies::consult(
        engine,
        cx,
        &policies,
        &flags,
        TurnCoordinate::StreamSettled,
        |t| {
            t.text_emitted = !text.is_empty();
            t.finish_reason = finish_reason.clone();
        },
    )
    .await?;
    if settled != TurnDirective::Proceed {
        return Err(TurnError::unbuilt(
            "policies",
            format!("stream_settled answered {settled:?}"),
        ));
    }
    // `fire_lifecycle(engine, HookEvent.turn_end, ...)` (`query.py:3924`).
    let mut turn_end = Map::new();
    turn_end.insert(
        "assistant_message_idx".into(),
        Value::from(flags.snapshot().assistant_message_idx),
    );
    turn_end.insert("finish_reason".into(), Value::from(finish.clone()));
    turn_end.insert("tool_call_count".into(), Value::from(0));
    turn_end.insert(
        "terminal".into(),
        Value::Bool(flags.snapshot().terminal_yielded),
    );
    let (_turn_end, turn_end_evt) =
        fire_lifecycle(engine, cx, HookEvent::TurnEnd, turn_end).await?;
    if let Some(evt) = turn_end_evt {
        yield_event(engine, cx, evt).await?;
    }
    // A round that came back with nothing the run can use (`query.py:3950`).
    let text_emitted = !text.is_empty();
    let empty = policies::consult(
        engine,
        cx,
        &policies,
        &flags,
        TurnCoordinate::EmptyModelTurn,
        |t| {
            t.text_emitted = text_emitted;
            t.finish_reason = finish_reason.clone();
        },
    )
    .await?;
    match empty {
        TurnDirective::Proceed => {}
        TurnDirective::EndTurn => return Ok(()),
        other => {
            return Err(TurnError::unbuilt(
                "policies",
                format!("a restart of the turn (empty_model_turn answered {other:?})"),
            ));
        }
    }
    // `tool_calls_ready` with no pending call (`query.py:4007`).
    let ready = policies::consult(
        engine,
        cx,
        &policies,
        &flags,
        TurnCoordinate::ToolCallsReady,
        |t| t.finish_reason = finish_reason.clone(),
    )
    .await?;
    match ready {
        TurnDirective::Proceed => {}
        TurnDirective::EndTurn => return Ok(()),
        other => {
            return Err(TurnError::unbuilt(
                "policies",
                format!("a restart of the turn (tool_calls_ready answered {other:?})"),
            ));
        }
    }
    // The no-tool branch: the cancel checkpoint, then the finish seams.
    let checkpoint = policies::consult(
        engine,
        cx,
        &policies,
        &flags,
        TurnCoordinate::CancelCheckpoint,
        |_| {},
    )
    .await?;
    if checkpoint == TurnDirective::EndTurn || engine.is_terminal() {
        return maybe_run_settled(engine, cx).await;
    }
    let stored = engine.with_state(cx, |s| s.stored_stream_error.clone());
    for seam in policies::FINISH_SEAMS {
        let stored = stored.clone();
        let directive = policies::consult(engine, cx, &policies, &flags, seam, |t| {
            t.text_emitted = text_emitted;
            t.stored_stream_error = stored;
        })
        .await?;
        match directive {
            TurnDirective::Proceed => {}
            TurnDirective::EndTurn => return Ok(()),
            other => {
                return Err(TurnError::unbuilt(
                    "policies",
                    format!("a restart of the turn ({seam:?} answered {other:?})"),
                ));
            }
        }
    }
    maybe_run_settled(engine, cx).await?;
    // `_reload_live_control` / `_inject_follow_up_into_history`: the
    // live-control area's; nothing is queued on a run without it.
    engine.transition_to(LoopState::Completed)?;
    Ok(())
}

/// A stream attempt that raised (`query.py:3776-3833`): `request_error`,
/// the partial into the transcript, the `stream_failed` seam, and what it
/// decided. Nobody claiming the failure raises it as itself.
async fn stream_failed(
    engine: &QueryEngine,
    cx: &mut CallCx,
    policies: &crate::runtime::turn_policies::TurnPolicyRegistry,
    flags: &TurnFlagsCell,
    error: crate::ports::PortError,
    text: String,
) -> Result<(), TurnError> {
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
    let (_errored, error_evt) =
        fire_lifecycle(engine, cx, HookEvent::RequestError, payload).await?;
    if let Some(evt) = error_evt {
        yield_event(engine, cx, evt).await?;
    }
    // `_persist_partial_attempt_to_history` (`query.py:3315`).
    if !text.is_empty() {
        let mut partial = Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::Text(TextBlock::new(text))],
        );
        partial.metadata.insert(
            crate::contracts::types::PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.into(),
            Value::Bool(true),
        );
        engine.with_state(cx, |s| s.history.push(partial));
    }
    let failure = error.clone();
    let directive = policies::consult(
        engine,
        cx,
        policies,
        flags,
        TurnCoordinate::StreamFailed,
        |t| t.stream_error = Some(failure),
    )
    .await?;
    match directive {
        TurnDirective::RestartTurn => Err(TurnError::unbuilt(
            "stream",
            "a restart of the turn after a failed stream attempt",
        )),
        TurnDirective::EndTurn => {
            let f = flags.snapshot();
            if !(f.terminal_yielded || f.backstop_armed) {
                // The run was closed on an answer it had already delivered.
                return Ok(());
            }
            // `break` out of the attempt loop: the round goes on with
            // nothing streamed, to the turn's end (`query.py:3834-3936`).
            let settled = policies::consult(
                engine,
                cx,
                policies,
                flags,
                TurnCoordinate::StreamSettled,
                |_| {},
            )
            .await?;
            if settled != TurnDirective::Proceed {
                return Err(TurnError::unbuilt(
                    "policies",
                    format!("stream_settled answered {settled:?}"),
                ));
            }
            let f = flags.snapshot();
            let mut turn_end = Map::new();
            turn_end.insert(
                "assistant_message_idx".into(),
                Value::from(f.assistant_message_idx),
            );
            turn_end.insert("finish_reason".into(), Value::Null);
            turn_end.insert("tool_call_count".into(), Value::from(0));
            turn_end.insert("terminal".into(), Value::Bool(f.terminal_yielded));
            let (_end, end_evt) = fire_lifecycle(engine, cx, HookEvent::TurnEnd, turn_end).await?;
            if let Some(evt) = end_evt {
                yield_event(engine, cx, evt).await?;
            }
            if f.terminal_yielded {
                if engine.is_terminal() {
                    return maybe_run_settled(engine, cx).await;
                }
                return Ok(());
            }
            Err(TurnError::unbuilt(
                "stream",
                "the forced-terminal backstop turn",
            ))
        }
        _ => Err(TurnError::Port(error)),
    }
}

fn policy_stop(area: &str, e: TurnError) -> crate::runtime::turn_policies::PolicyStop {
    crate::runtime::turn_policies::PolicyStop::Port(match e {
        TurnError::Port(p) => p,
        other => crate::runtime::query_engine::unbuilt_port_error(area, &other.to_string()),
    })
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
    synthesize_missing_tool_results(engine).map_err(|e| policy_stop("dispatch", e))?;
    let from = engine.state();
    let skip = kind != INTERNAL_ERROR_KIND && engine.rc().skip_terminal_hooks_on_llm_error;
    engine.with_state_host(|s| s.skip_terminal_hooks = skip);
    engine
        .transition_to(LoopState::Failed)
        .map_err(|e| policy_stop("integration", e))?;
    out.emit(state_change(engine, from, LoopState::Failed, kind))
        .await?;
    let mut error_payload = Map::new();
    error_payload.insert("kind".into(), Value::from(kind));
    error_payload.insert("message".into(), Value::from(raised.message().to_string()));
    // The verdict as the raised error carried it (`query.py:6396-6411`): the
    // reason whatever its taxonomy, and each flag the verdict has.
    if let Some(classified) = llm.as_ref().and_then(|e| e.classified_fields()) {
        if let Some(reason) = classified.reason {
            error_payload.insert("classified_reason".into(), Value::from(reason));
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

/// `_maybe_run_settled_event` (`query.py:1230`) while `run_settled_enabled`
/// is off.
async fn maybe_run_settled(engine: &QueryEngine, _cx: &CallCx) -> Result<(), TurnError> {
    if engine.rc().run_settled_enabled {
        return Err(TurnError::unbuilt("policies", "_maybe_run_settled_event"));
    }
    Ok(())
}

/// Step 4's guards: what `build_tool_surface`, `_run_catalogue_blocks`,
/// `_load_triggered_skill_bodies`, `_llm_history` and `build_context` do
/// nothing for.
fn guard_context_inputs(engine: &QueryEngine, cx: &CallCx) -> Result<(), TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let tools = cx.ports().tools.clone();
    if !tools.list_all(cx)?.is_empty() {
        return Err(TurnError::unbuilt(
            "tools",
            "build_tool_surface with registered tools",
        ));
    }
    if !config.pinned_skill_names.is_empty() {
        return Err(TurnError::unbuilt(
            "resume",
            "_run_catalogue_blocks with pinned skills",
        ));
    }
    if let Some(latest) = engine.latest_user_message()
        && latest.text().contains("<command-name>")
    {
        return Err(TurnError::unbuilt("resume", "_load_triggered_skill_bodies"));
    }
    let history = engine.history();
    let any_result = history.iter().any(|m| {
        m.content_blocks.iter().any(|b| {
            matches!(
                b,
                ContentBlock::ToolResult(_) | ContentBlock::ToolUse(_) | ContentBlock::ImageRef(_)
            )
        })
    });
    if any_result
        && (rc.tool_result_stale_trim_enabled
            || rc.tool_result_split_enabled
            || rc.tool_result_image_keep.is_some())
    {
        return Err(TurnError::unbuilt(
            "context",
            "_llm_history over tool results",
        ));
    }
    Ok(())
}

/// One estimate of the history, made once per round: the calibrated figure
/// the compaction gate reads and the uncalibrated one the request's prompt
/// estimate is built from.
#[derive(Clone, Copy, Debug)]
pub struct HistoryEstimate {
    pub calibrated: i64,
    pub uncalibrated: i64,
}

impl HistoryEstimate {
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

/// How one stream attempt ended.
pub enum Round {
    /// The provider finished; the text it streamed (maybe none), and the
    /// finish reason it sent (`None` for none, or for a round the stop flag
    /// cut short).
    Done {
        text: String,
        finish: Option<String>,
    },
    /// The provider raised (`except Exception as exc`, `query.py:3791`);
    /// the text it streamed before.
    Failed {
        error: crate::ports::PortError,
        text: String,
    },
}

/// The skeleton's assistant round for a text answer: the events and the
/// history `_stream_one_assistant_message` (`query.py:3559`) produces for a
/// provider stream of text blocks ending in `end_turn`, without tools. The
/// stream area replaces it with the whole of that function.
///
/// It advertises the (empty) tool surface, places the cache breakpoints,
/// carries the observability context and reads the stream under the idle
/// watchdog. A thinking block, a tool call, a finish other than `stop` and
/// the recovery of a failed or truncated stream are the stream area's, and
/// refused as not built.
pub async fn text_round(
    engine: &QueryEngine,
    cx: &mut CallCx,
    history: &[Arc<Message>],
    estimate: &HistoryEstimate,
) -> Result<Round, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    // `await _reload_live_control(engine)` (`query.py:3595`): a host that
    // keeps a queue reloads it before every assistant message; steers and
    // follow-ups are the live-control area's.
    if engine
        .host()
        .is_some_and(|host| host.has_attr("reload_live_control"))
    {
        return Err(TurnError::unbuilt(
            "live-control",
            "reload_live_control before an assistant message",
        ));
    }
    // The loop guard cuts a repeating tail while the stream is read
    // (`runtime/loop_guard.py`); it is the stream area's.
    if rc.loop_guard_enabled {
        return Err(TurnError::unbuilt(
            "stream",
            "the loop guard over the streamed text",
        ));
    }
    let model = engine.effective_model_name();
    let start = turn_event(
        engine,
        EventType::MessageStart,
        obj(json!({"turn_id": engine.turn_id(), "model": model, "role": "assistant"})),
    );
    yield_event(engine, cx, start).await?;
    // `turn_start`, `context_transform` and `request_prepare`
    // (`query.py:3702-3745`): with nothing registered they are the payload
    // back; a live registration is refused as not built.
    for (point, payload) in [
        (
            HookEvent::TurnStart,
            json!({"assistant_message_idx": 1, "history_len": history.len()}),
        ),
        (
            HookEvent::ContextTransform,
            json!({
                "history_len": history.len(),
                "system_prompt_sections": config.system_prompt_sections,
            }),
        ),
        (
            HookEvent::RequestPrepare,
            json!({"model": model, "message_count": history.len()}),
        ),
    ] {
        fire_lifecycle(engine, cx, point, obj(payload)).await?;
    }

    // The request: system sections, then the history as it is; sized on
    // the round's one estimate.
    let budgets = derive_budgets(&rc);
    let max_output_tokens =
        1.max((budgets.max_context as f64 * rc.llm_output_max_tokens_ratio) as i64);
    let mut messages: Vec<Arc<Message>> = Vec::with_capacity(history.len() + 1);
    let body: Vec<&str> = config
        .system_prompt_sections
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    let mut system_tokens = 0;
    if !config.system_prompt_sections.is_empty() && !body.is_empty() {
        let system = Arc::new(Message::new(
            MessageRole::System,
            vec![ContentBlock::Text(TextBlock::new(body.join("\n\n")))],
        ));
        system_tokens = estimate_history_tokens_both(std::iter::once(&system), &rc).1;
        messages.push(system);
    }
    messages.extend(history.iter().cloned());
    // `_normalize_outbound_system_messages`: a system message past the
    // first is turned into a user one (the context area's); the skeleton
    // refuses a history that carries one.
    if messages
        .iter()
        .skip(1)
        .any(|m| m.role == MessageRole::System)
    {
        return Err(TurnError::unbuilt(
            "context",
            "_normalize_outbound_system_messages over a non-leading system message",
        ));
    }
    // `apply_system_and_3(full_messages)` (`query.py:5036`).
    let cache_breakpoints: Vec<crate::contracts::llm::CacheBreakpoint> =
        crate::runtime::prompt_caching::placements(messages.len(), |i| {
            messages[i].role == MessageRole::System
        })
        .into_iter()
        .map(
            |(index, placement)| crate::contracts::llm::CacheBreakpoint {
                message_index: index as i64,
                cache_control_type: crate::contracts::llm::CacheControlType::FiveMinutes,
                rationale: placement.as_str().to_string(),
            },
        )
        .collect();
    // `_with_turn_context` (`query.py:5037`).
    if config.turn_context_provider.is_some() {
        return Err(TurnError::unbuilt(
            "policies",
            "_with_turn_context with a provider",
        ));
    }
    // `tool_surface_advertised` (`query.py:5212-5223`), claimed once the
    // event was handed over.
    let (advert, described) = tool_surface_advertisement(engine, cx)?;
    yield_event(engine, cx, advert).await?;
    if let Some((digest, audience)) = described {
        crate::runtime::tool_surface::note_surface_described(&digest, &audience);
    }
    // The calibration is bound to the model it was measured on
    // (`query.py:5226-5231`).
    let calibration_model = engine.with_state(cx, |s| s.token_estimate_calibration_model.clone());
    if calibration_model != model {
        let baseline = engine.with_state(cx, |s| s.token_estimate_calibration_baseline);
        engine.set_token_estimate_calibration(baseline, &model);
    }
    let rc = engine.rc();
    let request = request::build_llm_request(request::RequestArgs {
        model: model.clone(),
        messages,
        max_tokens: max_output_tokens,
        thinking_enabled: Some(engine.effective_thinking_enabled()),
        reasoning_effort: Some(engine.effective_reasoning_effort()),
        cache_breakpoints: Some(cache_breakpoints),
        // `_observability_context(engine, call_purpose="run", ...)` (`query.py:1675`).
        observability: Some(crate::contracts::llm::LLMObservabilityContext {
            tenant_id: Some(config.tenant_id.clone()),
            run_id: Some(config.run_id.clone()),
            parent_run_id: config.parent_run_id.clone(),
            session_id: Some(config.session_id.clone()),
            principal_id: None,
            agent_id: config.subagent_id.clone(),
            call_purpose: Some("run".into()),
            // `_provider_call_category` (`query.py:1952`).
            call_category: Some(
                if config.parent_run_id.is_some() {
                    "subagent_call"
                } else {
                    "agent_call"
                }
                .into(),
            ),
            cache_key: config.cache_key.clone(),
        }),
        ..request::RequestArgs::default()
    })
    .map_err(|e| TurnError::Internal(e.to_string()))?;
    let raw_estimate = estimate.uncalibrated
        + system_tokens
        + crate::runtime::request_budget::request_surface_tokens(&request.tools, &rc);
    let prompt_tokens =
        estimate_request_prompt_tokens_from(&request, &rc, estimate.uncalibrated + system_tokens);
    let request = fit_request_to_prompt_tokens(request, &rc, prompt_tokens).map_err(|e| {
        TurnError::unbuilt(
            "stream",
            format!("a request that does not fit the window: {e}"),
        )
    })?;

    // `_record_step_settings` (`query.py:5323`), after the fit.
    let settings = record_step_settings(engine, cx, &request, EMPTY_SURFACE_DIGEST, None)?;
    if rc.step_settings_event_enabled {
        let evt = turn_event(
            engine,
            EventType::StepSettings,
            obj(serde_json::to_value(&settings).unwrap_or(Value::Null)),
        );
        yield_event(engine, cx, evt).await?;
    }
    let overhead = crate::runtime::request_budget::estimate_request_overhead_tokens_uncalibrated(
        &request, &rc,
    );
    let dispatched = engine.history();
    let request_model = request.model.clone();
    engine.with_state(cx, |s| {
        s.last_fitted_request_max_tokens = Some(request.max_tokens);
        s.last_dispatched_prompt = Some((request_model.clone(), raw_estimate));
        s.dispatched_history = Some(dispatched);
        s.request_overhead_tokens_raw = overhead;
    });
    let calibration_request = request.clone();

    let llm = cx.ports().llm.clone();
    let mut text = String::new();
    // `result.reasoning_items` (`query.py:4927`): the opaque reasoning
    // records every delta may carry, kept for the assistant message.
    let mut reasoning_items: Vec<Map<String, Value>> = Vec::new();
    let mut stream = match cancellable_task(cx.cancel(), llm.stream_with_tools(cx, request)).await?
    {
        Ok(stream) => stream,
        Err(e @ crate::ports::PortError::Exception(_)) => {
            return Ok(Round::Failed { error: e, text });
        }
        Err(other) => return Err(other.into()),
    };
    let mut open: Option<i64> = None;
    let mut stop_reason: Option<String> = None;
    let mut kind: Option<crate::ports::llm::StreamKind> = None;
    // `_iter_with_idle_watchdog(_as_provider_deltas(upstream), ...)`
    // (`query.py:5429-5435`): every wait for the next delta has its budget.
    let timer_handle = engine.timer();
    let timer: &dyn crate::exec::clock::Timer = &**timer_handle;
    let mut watchdog = IdleWatchdog::new(&rc, first_delta_budget(&calibration_request, &rc));
    loop {
        let (active, window) = watchdog.budget();
        let began = timer.now();
        let mut waited = false;
        // The next item that is a delta: the others (`message_start`,
        // `content_block_start`, unknown events, items of the other kind)
        // are read within the same wait.
        let item = loop {
            let delay = wait_delay(active, began, timer, waited);
            waited = true;
            let outcome = match delay {
                Some(delay) => {
                    cancellable_task(cx.cancel(), timeout_task(timer, delay, stream.next(cx)))
                        .await?
                }
                None => Timed::Done(cancellable_task(cx.cancel(), stream.next(cx)).await?),
            };
            let next = match outcome {
                Timed::Elapsed => {
                    return Ok(Round::Failed {
                        error: watchdog.idle_error(active, window),
                        text,
                    });
                }
                Timed::Done(next) => next,
            };
            let item = match next {
                Ok(item) => item,
                Err(error) => return failed_round(error, text),
            };
            let Some(item) = item else { break None };
            // The first item decides the kind (`query.py:13650-13665`).
            let k = item.kind();
            if *kind.get_or_insert(k) != k {
                continue;
            }
            if let StreamItem::Event(ev) = &item
                && ev.name == "content_block_start"
            {
                let block = ev
                    .payload
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("text");
                if block != "text" {
                    return Err(TurnError::unbuilt("stream", format!("a {block} block")));
                }
            }
            if yields_delta(&item) {
                break Some(item);
            }
        };
        let Some(item) = item else { break };
        watchdog.observe(&item, timer.now());
        // `if engine.stop_requested: break` (`query.py:5436`), the first
        // statement of every iteration over the provider's deltas.
        if engine.stop_requested() {
            break;
        }
        match item {
            StreamItem::Event(ev) => match ev.name.as_str() {
                "content_block_stop" => {}
                "content_block_delta"
                    if ev.payload.get("kind").and_then(Value::as_str) == Some("thinking") =>
                {
                    return Err(TurnError::unbuilt("stream", "a thinking delta"));
                }
                "content_block_delta" => {
                    let delta = ev.payload.get("text").and_then(Value::as_str).unwrap_or("");
                    text_delta(engine, cx, &mut open, &mut text, delta).await?;
                }
                // `if delta.kind is usage and delta.usage` (`query.py:5470`):
                // an empty envelope is not one.
                "usage" if !ev.payload.is_empty() => {
                    if let Err(error) = add_usage(engine, cx, &calibration_request, &ev.payload) {
                        return failed_round(error, text);
                    }
                }
                "message_stop" => {
                    // `_normalise_finish_reason` (`llm/delta_bridge.py`).
                    let raw = ev
                        .payload
                        .get("stop_reason")
                        .map(|v| match v {
                            Value::String(s) => s.to_lowercase(),
                            other => other.to_string().to_lowercase(),
                        })
                        .unwrap_or_else(|| "stop".to_string());
                    stop_reason = Some(normalise_finish_reason(&raw).to_string());
                    // The finish delta ends the iteration (`query.py:5468`):
                    // what the provider sends after it is not read.
                    break;
                }
                name @ ("tool_use_start" | "tool_use_input_delta" | "tool_use_stop") => {
                    return Err(TurnError::unbuilt(
                        "stream",
                        format!("the provider event {name:?}"),
                    ));
                }
                // Unknown events are ignored, telemetry only.
                _ => {}
            },
            StreamItem::Delta(d) => {
                // `if delta.reasoning_items: result.reasoning_items.extend(...)`
                // (`query.py:5439`), before the delta's kind is looked at.
                if let Some(items) = d.reasoning_items.as_ref() {
                    reasoning_items.extend(items.iter().cloned());
                }
                match d.kind {
                    ProviderDeltaKind::Text => {
                        text_delta(
                            engine,
                            cx,
                            &mut open,
                            &mut text,
                            d.content.as_deref().unwrap_or(""),
                        )
                        .await?;
                    }
                    ProviderDeltaKind::Usage => {
                        if let Some(u) = d.usage.as_ref().filter(|u| !u.is_empty())
                            && let Err(error) = add_usage(engine, cx, &calibration_request, u)
                        {
                            return failed_round(error, text);
                        }
                    }
                    ProviderDeltaKind::Finish => {
                        // `result.finish_reason = delta.finish_reason; break`.
                        stop_reason = d.finish_reason.map(|f| f.as_str().to_string());
                        break;
                    }
                    // A transport heartbeat: it resets the watchdog and is
                    // nothing else (`query.py:5436-5747` has no branch for it).
                    ProviderDeltaKind::Progress => {}
                    other => {
                        return Err(TurnError::unbuilt("stream", format!("a {other:?} delta")));
                    }
                }
            }
        }
    }
    // Leaving the iteration drops the provider's stream, as the reference
    // leaves its generator behind at the `break`.
    drop(stream);
    // The finish reason of the round (`result.finish_reason`): `None` when
    // the stream ended without a finish or the stop flag cut it short;
    // `stop` is the model's own end of turn.
    if let Some(finish) = stop_reason.as_deref()
        && finish != "stop"
    {
        return Err(TurnError::unbuilt(
            "stream",
            format!("a round that stopped with {finish:?}"),
        ));
    }
    // Every exit closes a block still open (`query.py:5748-5768`).
    if let Some(idx) = open.take() {
        let stop = turn_event(
            engine,
            EventType::ContentBlockStop,
            obj(json!({"turn_id": engine.turn_id(), "block_idx": idx, "visibility": "public"})),
        );
        yield_event(engine, cx, stop).await?;
    }
    // `if assistant_blocks: engine.history.append(...)` (`query.py:3990`):
    // a round that streamed nothing appends nothing.
    let answer_text = text.clone();
    if !text.is_empty() {
        let mut answer = Message::new(
            MessageRole::Assistant,
            vec![ContentBlock::Text(TextBlock::new(text))],
        );
        // `reasoning_items=tuple(stream_result.reasoning_items) or None`.
        answer.reasoning_items = (!reasoning_items.is_empty()).then_some(reasoning_items);
        engine.with_state(cx, |s| s.history.push(answer));
    }
    // `response_received` (`query.py:3764`).
    fire_lifecycle(
        engine,
        cx,
        HookEvent::ResponseReceived,
        obj(json!({
            "finish_reason": stop_reason,
            "tool_call_count": 0,
            "text_length": answer_text.chars().count(),
        })),
    )
    .await?;
    Ok(Round::Done {
        text: answer_text,
        finish: stop_reason,
    })
}

/// The payload of `tool_surface_advertised` for the empty surface of a run
/// without tools (`_tool_surface_advertised_payload`, `query.py:1969`), and
/// the claim to record once it was handed over: the digest and the reader
/// when the advertisement describes the surface.
fn tool_surface_advertisement(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(TurnEvent, Option<(String, String)>), TurnError> {
    let config = engine.config();
    if !config.discovered_tools.is_empty() {
        // `seed_group_events` and the discovered tools of the surface.
        return Err(TurnError::unbuilt(
            "context",
            "the discovered tools of the advertised surface",
        ));
    }
    let policy = engine.effective_tool_policy();
    let surface = crate::runtime::tool_surface::read_tool_surface(&[]);
    let audience = if config.session_id.is_empty() {
        config.run_id.clone()
    } else {
        config.session_id.clone()
    };
    let describe =
        crate::runtime::tool_surface::surface_needs_describing(&surface.digest, &audience);
    let deferral = engine.with_state(cx, |s| s.tool_deferral.clone());
    let groups: Vec<Value> = crate::runtime::tool_deferral::group_states(
        deferral.as_ref(),
        &std::collections::HashSet::new(),
    )
    .into_iter()
    .map(|(name, load, state)| json!({"name": name, "load": load, "state": state}))
    .collect();
    let argument_names: std::collections::BTreeMap<&str, &[String]> = config
        .tool_roles
        .argument_aliases()
        .map(|(slot, names)| (slot.as_str(), names))
        .collect();
    let payload = obj(json!({
        "turn_id": engine.turn_id(),
        "tool_count": surface.names.len(),
        "tool_names": surface.names,
        "tool_surface_digest": surface.digest,
        "tool_surface_described": describe,
        "discovered_tool_names": [],
        "configured_pinned_tool_names": config.tool_visibility_policy.pinned,
        "forced_pinned_tool_names": policy.forced_pinned,
        "deferred_tool_groups": deferral.as_ref().map(|d| d.deferred_groups.clone()).unwrap_or_default(),
        "deferred_tool_count": deferral.as_ref().map_or(0, |d| d.deferred_names.len()),
        "tool_deferral_reasons": deferral.as_ref().map(|d| d.reasons.clone()).unwrap_or_default(),
        "tool_groups": groups,
        "retrieval_top_k": config.rc.tool_retrieval_top_k,
        "argument_names": argument_names,
        "tools": [],
    }));
    let claim = describe.then(|| (surface.digest.clone(), audience));
    Ok((
        turn_event(engine, EventType::ToolSurfaceAdvertised, payload),
        claim,
    ))
}

/// `_first_delta_budget(request, rc)` (`query.py:6156`): a request that
/// asked for thinking may stay silent for the reasoning budget before its
/// first token.
fn first_delta_budget(
    request: &LLMRequest,
    rc: &crate::contracts::runtime_constants::LoopConstants,
) -> Option<f64> {
    (request.extra.get("enable_thinking") == Some(&Value::Bool(true)))
        .then_some(rc.llm_stream_reasoning_idle_timeout_seconds)
}

/// What is left of a wait's budget: all of it on the first read, the rest
/// of it after items that were not deltas; `None` for a budget without end.
fn wait_delay(
    active: f64,
    began: std::time::Duration,
    timer: &dyn crate::exec::clock::Timer,
    waited: bool,
) -> Option<std::time::Duration> {
    if !active.is_finite() && active > 0.0 {
        return None;
    }
    // `wait_for` with a timeout of zero or less times out at once.
    let budget = std::time::Duration::try_from_secs_f64(active).unwrap_or_default();
    if !waited {
        return Some(budget);
    }
    Some((began + budget).saturating_sub(timer.now()))
}

/// The state `_iter_with_idle_watchdog` (`query.py:6170`) keeps between two
/// deltas: which budget the next wait gets, and when the last delta came.
struct IdleWatchdog {
    idle_timeout: f64,
    stall_threshold: f64,
    reasoning_idle_timeout: f64,
    first_delta_timeout: Option<f64>,
    last_delta_at: Option<std::time::Duration>,
    in_reasoning_window: bool,
    awaiting_first_token: bool,
}

impl IdleWatchdog {
    fn new(
        rc: &crate::contracts::runtime_constants::LoopConstants,
        first_delta_timeout: Option<f64>,
    ) -> Self {
        Self {
            idle_timeout: rc.llm_stream_idle_timeout_seconds,
            stall_threshold: rc.llm_stream_stall_threshold_seconds,
            reasoning_idle_timeout: rc.llm_stream_reasoning_idle_timeout_seconds,
            first_delta_timeout,
            last_delta_at: None,
            in_reasoning_window: false,
            awaiting_first_token: first_delta_timeout.is_some(),
        }
    }

    /// The budget of the next wait and the window it belongs to.
    fn budget(&self) -> (f64, &'static str) {
        match self.first_delta_timeout {
            Some(first) if self.awaiting_first_token => {
                (first.max(self.idle_timeout), "first_token")
            }
            _ if self.in_reasoning_window => (self.reasoning_idle_timeout, "reasoning"),
            _ => (self.idle_timeout, "baseline"),
        }
    }

    /// A delta came at `now`: the stall warning, then the windows.
    fn observe(&mut self, item: &StreamItem, now: std::time::Duration) {
        let (active, window) = self.budget();
        if let Some(last) = self.last_delta_at {
            let gap = now.saturating_sub(last).as_secs_f64();
            if gap > self.stall_threshold {
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG llm_stream.stall gap_s={gap:.1} stall_threshold_s={:.1} \
                     active_timeout_s={active:.1} window={window}",
                    self.stall_threshold
                );
            }
        }
        let kind = delta_kind(item);
        if kind == Some(ProviderDeltaKind::Thinking) {
            if !self.in_reasoning_window {
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG llm_stream.reasoning_window_open idle_timeout_s={:.1} \
                     reasoning_idle_timeout_s={}",
                    self.idle_timeout,
                    crate::contracts::config::python_float_repr(self.reasoning_idle_timeout)
                );
            }
            self.in_reasoning_window = true;
        } else if kind == Some(ProviderDeltaKind::Progress) {
        } else if self.in_reasoning_window {
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG llm_stream.reasoning_window_close delta_kind={}",
                kind.map_or("text", ProviderDeltaKind::as_str)
            );
            self.in_reasoning_window = false;
        }
        if kind != Some(ProviderDeltaKind::Progress) {
            self.awaiting_first_token = false;
        }
        self.last_delta_at = Some(now);
    }

    /// `LLMStreamIdleError`, classified as a timeout the next provider may
    /// answer (`query.py:6237-6256`).
    fn idle_error(&self, active: f64, window: &str) -> crate::ports::PortError {
        use crate::contracts::llm::{
            LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason,
        };
        let message = format!(
            "LLM stream idle for >{active:.1}s (window={window}, last_delta_seen=thinking={}) \
             \u{2014} terminating",
            if self.in_reasoning_window {
                "True"
            } else {
                "False"
            }
        );
        let error = LlmError::new(
            LlmErrorKind::StreamIdle,
            message.clone(),
            None,
            Some(ProviderFailure::new(
                ProviderFailureReason::Timeout,
                true,
                "",
            )),
        );
        crate::ports::PortError::Exception(
            crate::ports::Raised::new(LlmErrorKind::StreamIdle.class_chain(), message)
                .with_native(Arc::new(error)),
        )
    }
}

/// The kind of the `ProviderDelta` an item becomes, `None` for none.
fn delta_kind(item: &StreamItem) -> Option<ProviderDeltaKind> {
    match item {
        StreamItem::Delta(d) => Some(d.kind),
        StreamItem::Event(ev) => match ev.name.as_str() {
            "content_block_delta"
                if ev.payload.get("kind").and_then(Value::as_str) == Some("thinking") =>
            {
                Some(ProviderDeltaKind::Thinking)
            }
            "content_block_delta" | "content_block_stop" => Some(ProviderDeltaKind::Text),
            "tool_use_start" => Some(ProviderDeltaKind::ToolUseStart),
            "tool_use_input_delta" => Some(ProviderDeltaKind::ToolUseInput),
            "tool_use_stop" => Some(ProviderDeltaKind::ToolUseStop),
            "usage" => Some(ProviderDeltaKind::Usage),
            "message_stop" => Some(ProviderDeltaKind::Finish),
            _ => None,
        },
    }
}

/// Whether a stream item becomes a `ProviderDelta` of the reference
/// (`stream_events_to_provider_deltas`, `runtime/llm/delta_bridge.py:32`):
/// every delta does, and every event but `message_start`,
/// `content_block_start` and the unknown ones.
fn yields_delta(item: &StreamItem) -> bool {
    delta_kind(item).is_some()
}

/// `_emit_voluntary_completion` (`query.py:1037`) while no wind-down is
/// armed: the closing `message_stop` of a model that finished on its own.
pub fn voluntary_completion_event(engine: &QueryEngine) -> TurnEvent {
    let usage = engine.total_usage();
    turn_event(
        engine,
        EventType::MessageStop,
        obj(json!({
            "turn_id": engine.turn_id(),
            "stop_reason": "end_turn",
            "tokens_used": tokens_used_payload(&usage),
            "cache_hit_rate": usage.this_turn_cache_hit_rate(),
        })),
    )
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

/// How a raise inside the stream's iteration ends the round: an `Exception`
/// is the attempt's failure (`except Exception as exc`, `query.py:3791`),
/// anything else leaves the turn.
fn failed_round(error: crate::ports::PortError, text: String) -> Result<Round, TurnError> {
    match error {
        e @ crate::ports::PortError::Exception(_) => Ok(Round::Failed { error: e, text }),
        other => Err(other.into()),
    }
}

/// A usage envelope of the stream (`query.py:5470-5525`): the totals, and
/// when the provider reported the prompt, the observed size, the anchor and
/// the calibration; then the host's cache observer, whose raise is the
/// attempt's.
fn add_usage(
    engine: &QueryEngine,
    cx: &mut CallCx,
    request: &LLMRequest,
    usage: &Map<String, Value>,
) -> Result<(), crate::ports::PortError> {
    // `int(delta.usage.get(key, 0))`, in the reference's order; a value
    // `int()` refuses raises, as there.
    let n = |k: &str| usage.get(k).map_or(Ok(0), py_int);
    // `int(a or b or c)`: the first count that is truthy.
    let cache_read = [
        "cache_read_input_tokens",
        "cache_read_tokens",
        "cached_tokens",
    ]
    .iter()
    .filter_map(|k| usage.get(*k))
    .find(|v| crate::contracts::types::is_truthy(v))
    .map_or(Ok(0), py_int)?;
    let c = n("cache_creation_input_tokens")?;
    let i = n("input_tokens")?;
    let o = n("output_tokens")?;
    let r = cache_read;
    // `_charge_run_work_tokens` (`query.py:7124`): the tree's shared ledger,
    // minted if the run state has none, charged outside the state's lock.
    let rc = engine.rc();
    let allowances = crate::runtime::run_work_budget::RcAllowances::new(
        Some(rc.max_subagent_runs_per_tree),
        Some(rc.max_total_tokens_per_tree),
    );
    let ledger = engine
        .run_state()
        .with(|d| d.ensure_run_work_ledger(&allowances).clone());
    engine.with_state(cx, |s| {
        s.total_usage.add(i, o, r, c);
        if i > 0 {
            s.last_observed_prompt_tokens = i;
            // `note_observed_prompt` (`query_engine.py:4480`).
            if let Some(prefix) = s.dispatched_history.clone() {
                s.prompt_anchor = Some(crate::runtime::query_engine::state::PromptAnchor {
                    model: request.model.clone(),
                    prompt_tokens: i,
                    prefix,
                });
            }
        }
    });
    ledger.charge_tokens(i, o);
    if i > 0 {
        calibrate_token_estimate(engine, request, i);
    }
    // `observer.record_run_cache_hit_rate(...)` (`query.py:5515-5525`),
    // outside every lock; the count is that of the placement hints on the
    // request (`request.extra["cache_breakpoints"]`).
    let config = engine.config();
    if let Some(observer) = config.cache_observer.as_ref() {
        let breakpoints = request
            .extra
            .get("cache_breakpoints")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        observer.record_run_cache_hit_rate(
            cx,
            &config.tenant_id,
            r,
            i,
            i64::try_from(breakpoints).unwrap_or(i64::MAX),
        )?;
    }
    Ok(())
}

/// `int(value)` of a usage count: an integer as it is, a float truncated
/// toward zero, a bool as 0 or 1, a string parsed as a base-10 literal
/// (surrounding whitespace, a sign and single underscores between digits
/// allowed); anything else raises as `int()` does.
fn py_int(value: &Value) -> Result<i64, crate::ports::PortError> {
    let raise = |class: &str, message: String| {
        crate::ports::PortError::exception(
            [
                format!("builtins.{class}"),
                "builtins.Exception".to_owned(),
                "builtins.BaseException".to_owned(),
            ],
            message,
        )
    };
    let type_error = |name: &str| {
        raise(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, \
                 not '{name}'"
            ),
        )
    };
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int);
            }
            let float = number.as_f64().unwrap_or(f64::NAN);
            if float.is_nan() {
                return Err(raise(
                    "ValueError",
                    "cannot convert float NaN to integer".into(),
                ));
            }
            if float.is_infinite() {
                return Err(raise(
                    "OverflowError",
                    "cannot convert float infinity to integer".into(),
                ));
            }
            // `as` saturates beyond the range, where Python's int grows.
            Ok(float.trunc() as i64)
        }
        Value::String(text) => parse_int_literal(text).ok_or_else(|| {
            raise(
                "ValueError",
                format!("invalid literal for int() with base 10: '{text}'"),
            )
        }),
        Value::Null => Err(type_error("NoneType")),
        Value::Array(_) => Err(type_error("list")),
        Value::Object(_) => Err(type_error("dict")),
    }
}

/// `int(text)` for base 10, `None` when `int()` would refuse it.
fn parse_int_literal(text: &str) -> Option<i64> {
    let body = text.trim();
    let (negative, digits) = match body.as_bytes().first()? {
        b'-' => (true, &body[1..]),
        b'+' => (false, &body[1..]),
        _ => (false, body),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|ch| ch.is_ascii_digit() || ch == '_')
    {
        return None;
    }
    let mut out: i64 = 0;
    for ch in digits.chars().filter(char::is_ascii_digit) {
        out = out
            .saturating_mul(10)
            .saturating_add(i64::from(ch as u8 - b'0'));
    }
    Some(if negative { -out } else { out })
}

/// `_calibrate_token_estimate(engine, request, observed)` (`query.py:5771`)
/// for a usage report (`exact=False`).
fn calibrate_token_estimate(engine: &QueryEngine, request: &LLMRequest, observed: i64) {
    if request.model != engine.effective_model_name() {
        return;
    }
    let (bound, baseline) = engine.with_state_host(|s| {
        (
            s.token_estimate_calibration_model.clone(),
            s.token_estimate_calibration_baseline,
        )
    });
    if bound != request.model {
        engine.set_token_estimate_calibration(baseline, &request.model);
    }
    let rc = engine.rc();
    if !rc.token_estimate_calibration_enabled || observed <= 0 {
        return;
    }
    let raw =
        crate::runtime::request_budget::estimate_request_prompt_tokens_uncalibrated(request, &rc);
    if raw <= 0 {
        return;
    }
    let measured = (observed as f64 / raw as f64).clamp(1.0, 4.0);
    let current = rc.token_estimate_calibration;
    let smoothed = py_round3(current + (measured - current) * 0.5);
    if (smoothed - current).abs() < 0.02 {
        return;
    }
    engine.set_token_estimate_calibration(smoothed, &request.model);
}

/// `round(x, 3)`: to the nearest thousandth, ties to even.
fn py_round3(x: f64) -> f64 {
    (x * 1000.0).round_ties_even() / 1000.0
}

/// The digest of an empty tool surface: SHA-256 of nothing.
pub const EMPTY_SURFACE_DIGEST: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// `_tool_policy_digest` (`query.py:1882`).
fn tool_policy_digest(policy: &crate::contracts::tool_registry::ToolVisibilityPolicy) -> String {
    crate::contracts::observability::digest_of(&json!({
        "visible": policy.visible,
        "blocked": policy.blocked,
        "pinned": policy.pinned,
        "forced_pinned": policy.forced_pinned,
    }))
}

/// `_record_step_settings` (`query.py:1898`).
fn record_step_settings(
    engine: &QueryEngine,
    cx: &mut CallCx,
    request: &LLMRequest,
    tool_surface_digest: &str,
    forced_tool: Option<&str>,
) -> Result<crate::contracts::step_settings::StepSettings, TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let provider_model = match cx.ports().provider_chain.clone() {
        Some(chain) => Some(chain.current_model_name(cx)?),
        None => None,
    };
    let thinking = request
        .extra
        .get("enable_thinking")
        .and_then(Value::as_bool);
    let effort = request
        .extra
        .get("reasoning_effort")
        .and_then(Value::as_str);
    let (rules_mark, previous) = engine.with_state(cx, |s| {
        (s.tool_rules_mark.clone(), s.last_step_settings.clone())
    });
    let values = obj(json!({
        "turn_id": engine.turn_id(),
        "model": request.model,
        "provider_model": provider_model,
        // `_provider_chain_advances`: the stream area's count; no chain
        // advances on the skeleton's path.
        "provider_rung": 0,
        "thinking_enabled": thinking,
        "reasoning_effort": effort,
        "forced_tool": forced_tool,
        "tool_surface_digest": tool_surface_digest,
        "tool_count": request.tools.len(),
        "tool_policy_digest": tool_policy_digest(&engine.effective_tool_policy()),
        "rules_mark": rules_mark,
        "execution_profile": config.execution_profile,
        "run_mode": config.run_mode,
        "max_output_tokens": request.max_tokens,
        "context_window": rc.model_context_window,
        "max_turns_per_run": rc.max_turns_per_run,
        "tool_timeout_seconds": rc.tool_timeout_seconds as f64,
        // `last_request_manifest`: the observability area's; `None` while
        // no manifest sink is wired.
        "request_manifest_id": Value::Null,
    }));
    if config.request_manifest_sink.is_some() {
        return Err(TurnError::unbuilt(
            "stream",
            "_manifest_request with a manifest sink",
        ));
    }
    let settings =
        crate::contracts::step_settings::settle_step_settings(&values, previous.as_ref())
            .map_err(TurnError::Internal)?;
    engine.with_state(cx, |s| s.last_step_settings = Some(settings.clone()));
    if !settings.changed.is_empty() {
        tracing::info!(
            target: "protocore.runtime.query",
            "DIAG query.step_settings.changed run={} turn={} attempt={} changed={}",
            config.run_id,
            settings.turn_id,
            settings.attempt,
            settings.changed.join(",")
        );
    }
    Ok(settings)
}

/// `_run_catalogue_blocks` (`query.py:13277`): the skill catalogue, built
/// once per run, then the held-back tools' catalogue (empty on a surface
/// with no tools).
async fn run_catalogue_blocks(engine: &QueryEngine, cx: &mut CallCx) -> Result<String, TurnError> {
    let rc = engine.rc();
    let built = engine.with_state(cx, |s| s.skill_catalog_block.clone());
    if let Some(block) = built
        && !rc.skills_hot_reload_enabled
    {
        return Ok(block);
    }
    let config = engine.config();
    let store = cx.ports().skills.clone();
    let entries = match cancellable_task(cx.cancel(), store.list(cx, &config.account_id)).await? {
        Ok(entries) => entries,
        Err(e @ crate::ports::PortError::Exception(_)) if !is_unbuilt(&e) => {
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG skill_catalog.list_failed run_id={}",
                config.run_id
            );
            Vec::new()
        }
        Err(other) => return Err(other.into()),
    };
    if !entries.is_empty() {
        return Err(TurnError::unbuilt(
            "resume",
            "render_skills_catalog of enabled skills",
        ));
    }
    // `render_skills_catalog([])` is "" (`skill_index.py:62`);
    // `_report_skill_catalog_drift` has nothing to compare on a run not
    // resumed from a snapshot that recorded a catalogue.
    engine.with_state(cx, |s| s.skill_catalog_block = Some(String::new()));
    Ok(String::new())
}

/// `build_tool_surface(engine)` (`tool_deferral.py:856`) on a registry with
/// no tools: the deferral is decided once, and holds nothing back.
fn build_tool_surface(engine: &QueryEngine, cx: &mut CallCx) -> Result<(), TurnError> {
    let restored = engine.with_state(cx, |s| s.restored_deferred_groups.clone());
    if restored.is_some() {
        return Err(TurnError::unbuilt(
            "tools",
            "replaying restored deferred tool groups",
        ));
    }
    engine.with_state(cx, |s| {
        if s.tool_deferral.is_none() {
            s.tool_deferral = Some(crate::runtime::tool_deferral::ToolDeferral::default());
        }
    });
    Ok(())
}

async fn text_delta(
    engine: &QueryEngine,
    cx: &mut CallCx,
    open: &mut Option<i64>,
    text: &mut String,
    delta: &str,
) -> Result<(), TurnError> {
    if delta.is_empty() {
        return Ok(());
    }
    if open.is_none() {
        let (idx, turn_id) = {
            let run_id = engine.config().run_id.clone();
            engine.with_state(cx, |s| (s.next_block_idx(), s.turn_id(&run_id)))
        };
        *open = Some(idx);
        let start = turn_event(
            engine,
            EventType::ContentBlockStart,
            obj(
                json!({"turn_id": turn_id, "block_idx": idx, "kind": "text", "visibility": "public"}),
            ),
        );
        yield_event(engine, cx, start).await?;
    }
    text.push_str(delta);
    let evt = turn_event(
        engine,
        EventType::ContentBlockDelta,
        obj(json!({
            "turn_id": engine.turn_id(),
            "block_idx": open.unwrap_or_default(),
            "delta": {"type": "text_delta", "text": delta},
        })),
    );
    yield_event(engine, cx, evt).await
}

/// The turn's policy set and its consultations (`_effective_policies`,
/// `_turn_at`, `policies.apply`).
pub mod policies {
    use std::sync::Arc;

    use futures::future::BoxFuture;

    use super::{QueryEngine, TurnError, turn_event, voluntary_completion_event, yield_event};
    use crate::contracts::turn_policy::{
        TurnContext, TurnCoordinate, TurnDirective, TurnFlagsCell,
    };
    use crate::contracts::types::SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE;
    use crate::exec::emitter::Closed;
    use crate::ports::PortError;
    use crate::ports::drive::CallCx;
    use crate::ports::policy::TurnState;
    use crate::runtime::events::envelope::TurnEvent;
    use crate::runtime::events::types::EventType;
    use crate::runtime::turn_policies::cancellation::CancellationPolicy;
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

    /// The policies the skeleton builds of the core's set
    /// (`_CORE_TURN_POLICIES`, `query.py:13710`), by name. The others need
    /// loop primitives of areas not built yet; a run on the skeleton never
    /// reaches the seams where they would act differently for a text answer.
    pub const SKELETON_POLICIES: [&str; 5] = [
        "longfile_convergence",
        "empty_model_turn",
        "provider_failure",
        "cancellation",
        "empty_completion_guard",
    ];

    /// Where a policy's events go: the drive, through the public delivery
    /// boundary, like every event of the turn.
    struct TurnSink<'a> {
        engine: &'a QueryEngine,
        cx: &'a CallCx,
        failed: Option<TurnError>,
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

    fn not_built(what: &str) -> PortError {
        crate::runtime::query_engine::unbuilt_port_error("policies", what)
    }

    /// `_policy_state_change` (`query.py:928`).
    fn policy_state_change(engine: &QueryEngine, reason: &str) -> TurnEvent {
        let state = engine.state().as_str();
        turn_event(
            engine,
            EventType::StateChanged,
            super::obj(serde_json::json!({"from": state, "to": state, "reason": reason})),
        )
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
            has_terminal_tool_result: Arc::new(move |_, _| {
                Ok(crate::runtime::query::has_tool_result(&e1.history()))
            }),
            has_final_answer: Arc::new(move |_, _| Ok(e2.has_final_answer())),
            // `_empty_completion_redrives_spent` (`query.py:835`).
            redrives_spent: Arc::new(move |_, _| {
                let budget = e3.ensure_recovery_budget();
                let spent = e3.with_state_host(|s| s.per_turn.empty_completion_redrive_count);
                if !budget.permits(Some(e3.clock().time()), 0.0) {
                    return Ok(spent.max(e3.rc().empty_completion_guard_max_redrives));
                }
                Ok(spent)
            }),
            // `_charge_empty_completion_redrive` (`query.py:850`).
            charge_redrive: Arc::new(move |_, _| {
                e4.with_state_host(|s| s.per_turn.empty_completion_redrive_count += 1);
                e4.ensure_recovery_budget();
                let now = e4.clock().time();
                let bounds = e4.recovery_bounds();
                e4.run_state().with(|d| {
                    d.ensure_recovery_budget(&bounds).draw(
                        crate::contracts::recovery::RecoveryKind::EmptyResponse.as_str(),
                        Some(now),
                    )
                });
                Ok(())
            }),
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
                    out.emit(voluntary_completion_event(&engine)).await?;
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
                // `_maybe_seal_longfile_at_voluntary_finish`: a seal needs a
                // file in flight, and a file is in flight only after a chunk
                // tool ran; the skeleton dispatches none.
                event_source(|_, _, _| Box::pin(async { Ok(()) })),
                long_file_drive(move |_, _, _| {
                    let engine = engine.clone();
                    Box::pin(async move {
                        register_completed_turn(&engine);
                        // `decide_next_forced_tool`: no file in flight, no
                        // forced tool.
                        Ok(false)
                    })
                }),
            )
        };
        let set: Vec<Arc<dyn NativeTurnPolicy>> = vec![
            Arc::new(longfile),
            Arc::new(empty_model_turn(engine)),
            Arc::new(provider_failure(engine)),
            Arc::new(CancellationPolicy::new(teardown)),
            Arc::new(guard),
        ];
        TurnPolicyRegistry::new(set).expect("the skeleton's policies are in TURN_POLICY_ORDER")
    }

    /// `EmptyModelTurnPolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13747`).
    /// The reasoning traps need a round that streamed reasoning, which the
    /// skeleton's round refuses before it gets here; their primitives say so
    /// if reached.
    fn empty_model_turn(engine: &QueryEngine) -> EmptyModelTurnPolicy {
        use crate::runtime::turn_policies::RunCounter;
        let counter = |read: fn(&crate::runtime::query_engine::EngineState) -> i64,
                       write: fn(
            &mut crate::runtime::query_engine::EngineState,
            Option<i64>,
        ) -> i64| {
            let (e1, e2, e3) = (engine.clone(), engine.clone(), engine.clone());
            RunCounter {
                read: Arc::new(move |_, _| Ok(e1.with_state_host(|s| read(s)))),
                charge: Arc::new(move |_, _| Ok(e2.with_state_host(|s| write(s, None)))),
                reset: Arc::new(move |_, _| {
                    e3.with_state_host(|s| write(s, Some(0)));
                    Ok(())
                }),
            }
        };
        let empty_rounds = {
            let mut c = counter(
                |s| s.consecutive_empty_responses,
                |s, to| {
                    s.consecutive_empty_responses = to.unwrap_or(s.consecutive_empty_responses + 1);
                    s.consecutive_empty_responses
                },
            );
            // `_charge_empty_round` (`query.py:513`) draws on the recovery
            // budget, which is the recovery area's.
            c.charge =
                Arc::new(|_, _| Err(not_built("_charge_empty_round (recovery_budget.draw)")));
            c
        };
        let post_tool_nudges = counter(
            |s| s.per_turn.post_tool_empty_nudge_count,
            |s, to| {
                s.per_turn.post_tool_empty_nudge_count =
                    to.unwrap_or(s.per_turn.post_tool_empty_nudge_count + 1);
                s.per_turn.post_tool_empty_nudge_count
            },
        );
        let reasoning_cut_rounds = counter(
            |s| s.reasoning_length_cut_count,
            |s, to| {
                s.reasoning_length_cut_count = to.unwrap_or(s.reasoning_length_cut_count + 1);
                s.reasoning_length_cut_count
            },
        );
        let nudge_engine = engine.clone();
        let state_engine = engine.clone();
        EmptyModelTurnPolicy::new(EmptyModelTurnArgs {
            empty_rounds,
            reasoning_cut_rounds,
            post_tool_nudges,
            append_continue_prompt: Arc::new(|_, _| {
                Err(not_built("_append_thinking_continue_prompt"))
            }),
            append_post_tool_nudge: Arc::new(move |_, _| {
                append_post_tool_empty_nudge(&nudge_engine);
                Ok(())
            }),
            continue_prompt_event: Arc::new(|_, _, _, _| {
                Err(not_built("_policy_continue_prompt_event"))
            }),
            reasoning_cut_step: Arc::new(|_, _, _| Err(not_built("_step_reasoning_after_cut"))),
            // `clear_reasoning_recovery_overrides()`: the skeleton sets none.
            reasoning_cut_restore: Arc::new(|_, _| Ok(())),
            append_reasoning_cut_nudge: Arc::new(|_, _| {
                Err(not_built("_append_reasoning_cut_nudge"))
            }),
            reasoning_cut_event: Arc::new(|_, _, _, _, _| {
                Err(not_built("_policy_reasoning_cut_event"))
            }),
            enter_wind_down: wind_down_entry(engine),
            wind_down_budget: Arc::new(|_, _, _| Err(not_built("_soft_stop_turn_budget"))),
            llm_terminal: Arc::new(|_, _, _, _, _| {
                Box::pin(async { Err(PolicyStop::Port(not_built("_emit_llm_terminal"))) })
            }),
            state_change: Arc::new(move |_, _, reason| {
                Ok(policy_state_change(&state_engine, reason))
            }),
            // `_forced_terminal.request_mode(engine) is not None`: the
            // dispatch area's forcing; the skeleton never forces a request.
            forcing_terminal_call: Arc::new(|_, _| Ok(false)),
        })
    }

    /// `_enter_soft_stop(engine, ...)` (`query.py:346`): no events while the
    /// wind-down is switched off (the caller then takes its own terminal),
    /// and not built when it is on. The skeleton never arms one, so
    /// `is_armed` is false.
    fn wind_down_entry(
        engine: &QueryEngine,
    ) -> crate::runtime::turn_policies::run_ceilings::WindDownEntry {
        let engine = engine.clone();
        Arc::new(move |_, _, _, _, _| {
            if !engine.rc().soft_stop_enabled {
                return Ok(Vec::new());
            }
            Err(not_built("_enter_soft_stop"))
        })
    }

    /// `ProviderFailurePolicy(...)` of `_CORE_TURN_POLICIES` (`query.py:13852`).
    /// The crash path (anything outside the `LLMError` family) and the
    /// terminal are the skeleton's; a chain advance with a chain wired, a
    /// retry in place, a wind-down, the context-overflow recovery and the
    /// preserved-answer finish are the stream area's and say so if reached.
    fn provider_failure(engine: &QueryEngine) -> ProviderFailurePolicy {
        use crate::runtime::turn_policies::RunCounter;
        use crate::runtime::turn_policies::provider_failure::ErrorLogger;
        let logger = |engine: QueryEngine, name: &'static str| -> ErrorLogger {
            Arc::new(move |_, _, exc| {
                let raised = exc.raised();
                let config = engine.config();
                tracing::warn!(
                    target: "protocore.runtime.query",
                    "DIAG {} run={} tenant={} turn={} exception={} message={}",
                    name,
                    config.run_id,
                    config.tenant_id,
                    engine.turn_id(),
                    raised.class().rsplit('.').next().unwrap_or("Exception"),
                    raised.message()
                );
                Ok(())
            })
        };
        let (e1, e2, e3, e4, e5, e6) = (
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
            engine.clone(),
        );
        ProviderFailurePolicy::new(ProviderFailureArgs {
            advance_chain: Arc::new(|cx, _, _, _| {
                // `_advance_provider_chain`: "" with no chain configured.
                let chained = cx.ports().provider_chain.is_some();
                crate::ports::ready(if chained {
                    Err(not_built("_advance_provider_chain with a provider chain"))
                } else {
                    Ok(String::new())
                })
            }),
            context_overflow: Arc::new(|_, _, _, _| {
                Box::pin(async {
                    Err(PolicyStop::Port(not_built(
                        "_handle_context_window_exceeded",
                    )))
                })
            }),
            has_preserved_answer: {
                let engine = engine.clone();
                Arc::new(move |_, _| preserve_completed_answer_on_stream_error(&engine))
            },
            has_terminal_tool_result: Arc::new(move |_, _| {
                Ok(super::has_tool_result(&e1.history()))
            }),
            has_final_answer: Arc::new(move |_, _| Ok(e2.has_final_answer())),
            produced_output: {
                let engine = engine.clone();
                Arc::new(move |_, _| Ok(run_produced_output(&engine)))
            },
            preserved_finish: Arc::new(|_, _, _, _| {
                Box::pin(async {
                    Err(PolicyStop::Port(not_built(
                        "_complete_run_on_preserved_answer",
                    )))
                })
            }),
            wind_down: wind_down_entry(engine),
            wind_down_budget: Arc::new(|_, _, _| Err(not_built("_soft_stop_turn_budget"))),
            llm_terminal: Arc::new(move |_, _, exc, kind, out| {
                let engine = e3.clone();
                Box::pin(async move { super::emit_llm_terminal(&engine, exc, kind, out).await })
            }),
            fallback_event: Arc::new(|_, _, _, _, _| Err(not_built("_policy_fallback_event"))),
            retry_event: Arc::new(|_, _, _, _, _, _| {
                Err(not_built("_policy_transient_retry_event"))
            }),
            commit_usage: Arc::new(|_, _, _, _, _, _| Err(not_built("_policy_commit_usage"))),
            backoff: Arc::new(|_, _, _| 0.0),
            may_retry: Arc::new(|_, _| Err(not_built("_transient_retry_permitted"))),
            await_backoff: Arc::new(|_, _, _| {
                crate::ports::ready(Err(not_built("_await_transient_retry_backoff")))
            }),
            retries: RunCounter {
                read: Arc::new(move |_, _| {
                    Ok(e4.with_state_host(|s| s.per_turn.transient_stream_retry_count))
                }),
                charge: Arc::new(move |_, _| {
                    Ok(e5.with_state_host(|s| {
                        s.per_turn.transient_stream_retry_count += 1;
                        s.per_turn.transient_stream_retry_count
                    }))
                }),
                reset: Arc::new(move |_, _| {
                    e6.with_state_host(|s| s.per_turn.transient_stream_retry_count = 0);
                    Ok(())
                }),
            },
            log_crash: logger(engine.clone(), "query.stream_crashed"),
            log_failure: logger(engine.clone(), "query.stream_failed"),
            store_stream_error: {
                let engine = engine.clone();
                Arc::new(move |exc, kind| {
                    engine.with_state_host(|s| s.stored_stream_error = Some((exc, kind)))
                })
            },
            error_reader: Arc::new(crate::runtime::loop_strategies::llm_error_of),
            model_changed_event: None,
            current_rung: None,
            draw_retry: Some(Arc::new(|_, _| Err(not_built("_draw_transient_retry")))),
        })
    }

    /// `_this_round_messages` (`query.py:7630`): the history after the last
    /// genuine user message.
    fn this_round_messages(
        history: &crate::ports::history::HistorySnapshot,
    ) -> Vec<&crate::contracts::types::Message> {
        use crate::contracts::types::{
            MessageOrigin, MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY,
        };
        let mut start = 0;
        for (index, message) in history.iter().enumerate() {
            let synthetic = message
                .metadata
                .get(SYNTHETIC_RECOVERY_METADATA_KEY)
                .is_some_and(|v| {
                    !matches!(v, serde_json::Value::Null | serde_json::Value::Bool(false))
                        && v != ""
                });
            if message.role == MessageRole::User
                && !synthetic
                && message.origin() != MessageOrigin::Compaction
            {
                start = index + 1;
            }
        }
        history.iter().skip(start).collect()
    }

    /// `_run_produced_output` (`query.py:7662`).
    fn run_produced_output(engine: &QueryEngine) -> bool {
        use crate::contracts::types::{COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, MessageRole};
        let history = engine.history();
        for message in this_round_messages(&history) {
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
    fn preserve_completed_answer_on_stream_error(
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
        Err(not_built("_has_visible_assistant_prose_after_work"))
    }

    /// `_append_empty_completion_redrive_nudge` (`query.py:8671`).
    fn append_empty_completion_redrive_nudge(engine: &QueryEngine) {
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
    async fn empty_completion_terminal(
        engine: &QueryEngine,
        out: &mut dyn EventSink,
    ) -> Result<(), PolicyStop> {
        super::synthesize_missing_tool_results(engine)
            .map_err(|e| PolicyStop::Port(not_built(&e.to_string())))?;
        let from = engine.state();
        let reason = "no_answer_empty_completion";
        engine
            .transition_to(crate::runtime::loop_state::LoopState::Failed)
            .map_err(|e| PolicyStop::Port(not_built(&e.to_string())))?;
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
    fn append_post_tool_empty_nudge(engine: &QueryEngine) {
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

    /// `longfile_convergence.register_completed_turn` (`:458`) and
    /// `register_turn_byte_production` (`:444`).
    fn register_completed_turn(engine: &QueryEngine) {
        let enabled = engine.rc().longfile_convergence_enabled;
        engine.with_state_host(|s| {
            let added = std::mem::take(&mut s.longfile_turn_added_bytes);
            if enabled && !added {
                s.turns_since_last_byte_adding_mutation += 1;
            }
        });
    }

    /// `_emit_dispatch_cancel_teardown` (`query.py:3191`).
    async fn cancel_teardown(
        engine: &QueryEngine,
        _cx: &CallCx,
        out: &mut dyn EventSink,
    ) -> Result<(), PolicyStop> {
        super::synthesize_missing_tool_results(engine)
            .map_err(|e| PolicyStop::Port(not_built(&e.to_string())))?;
        let from = engine.state();
        engine
            .transition_to(crate::runtime::loop_state::LoopState::Cancelled)
            .map_err(|e| PolicyStop::Port(not_built(&e.to_string())))?;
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
        let installed = cx.ports().turn_policies.clone();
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
    /// policies.apply(turn): yield evt`. Returns the directive.
    pub async fn consult(
        engine: &QueryEngine,
        cx: &CallCx,
        policies: &TurnPolicyRegistry,
        flags: &TurnFlagsCell,
        coordinate: TurnCoordinate,
        fill: impl FnOnce(&mut TurnContext),
    ) -> Result<TurnDirective, TurnError> {
        if policies.at(coordinate).is_empty() {
            return Ok(TurnDirective::Proceed);
        }
        let state: Arc<dyn TurnState> = engine.turn_state();
        let mut turn = TurnContext::new(state, flags.clone(), coordinate);
        fill(&mut turn);
        let mut sink = TurnSink {
            engine,
            cx,
            failed: None,
        };
        let result = policies.apply(cx, &mut turn, &mut sink).await;
        if let Some(failed) = sink.failed.take() {
            return Err(failed);
        }
        result?;
        Ok(turn.outcome.snapshot().directive)
    }
}

/// The context bundle a round is streamed from: what `build_context`
/// (`context_manager.build_context`) puts in a request, as far as the
/// skeleton builds it - the history as it is, and the one estimate of it
/// the round's compaction gate and request size read.
#[derive(Clone)]
pub struct RoundContext {
    pub history: Vec<Arc<Message>>,
    pub estimate: HistoryEstimate,
}
