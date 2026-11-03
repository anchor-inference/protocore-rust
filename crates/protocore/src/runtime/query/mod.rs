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
    let stop_reason = event.payload.get("stop_reason").cloned();
    if stop_reason.as_ref().and_then(Value::as_str) == Some(StopReason::ToolUse.as_str()) {
        return event;
    }
    let state = engine.state();
    let reason = stop_reason.as_ref().and_then(Value::as_str);
    let (outcome, cause) =
        if reason == Some(StopReason::Cancelled.as_str()) || state == LoopState::Cancelled {
            ("stopped", json!({"kind": StopReason::Cancelled.as_str()}))
        } else if reason == Some(StopReason::Error.as_str()) || state == LoopState::Failed {
            ("failed", json!({"kind": StopReason::Error.as_str()}))
        } else {
            ("completed", Value::Null)
        };
    let payload = &mut event.payload;
    payload.insert(
        "has_final_answer".into(),
        Value::Bool(engine.has_final_answer()),
    );
    payload.insert("outcome".into(), Value::from(outcome));
    payload.insert("cause".into(), cause.clone());
    payload.insert("leftover_queued".into(), Value::Array(Vec::new()));
    // `recoverable_after` is `None` for every outcome but `failed` with a
    // provider verdict, which only the stream area produces.
    payload.insert("recoverable_after".into(), Value::Null);
    event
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
    let snapshot = source.snapshot(engine)?;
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
    let history = request::shared_messages(&engine.history());
    let estimate = HistoryEstimate::of(&history, &rc);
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
        Err(crate::ports::PortError::Exception(_)) => {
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
    text_round(engine, cx, &history, &estimate).await?;
    let settled = policies::consult(
        engine,
        cx,
        &policies,
        &flags,
        TurnCoordinate::StreamSettled,
        |t| {
            t.text_emitted = true;
            t.finish_reason = StopReason::EndTurn.as_str().to_string();
        },
    )
    .await?;
    if settled != TurnDirective::Proceed {
        return Err(TurnError::unbuilt(
            "policies",
            format!("stream_settled answered {settled:?}"),
        ));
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
    for seam in policies::FINISH_SEAMS {
        let directive = policies::consult(engine, cx, &policies, &flags, seam, |t| {
            t.text_emitted = true;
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

/// The skeleton's assistant round for a text answer: the events and the
/// history `_stream_one_assistant_message` (`query.py:3559`) produces for a
/// provider stream of text blocks ending in `end_turn`, without tools. The
/// stream area replaces it with the whole of that function.
///
/// Known differences, all of them that area's: no `tool_surface_advertised`
/// event (`query.py:5214`), no cache breakpoints, no observability context,
/// no idle watchdog, no recovery of a failed or truncated stream.
pub async fn text_round(
    engine: &QueryEngine,
    cx: &mut CallCx,
    history: &[Arc<Message>],
    estimate: &HistoryEstimate,
) -> Result<(), TurnError> {
    let config = engine.config();
    let rc = engine.rc();
    let model = engine.effective_model_name();
    let start = turn_event(
        engine,
        EventType::MessageStart,
        obj(json!({"turn_id": engine.turn_id(), "model": model, "role": "assistant"})),
    );
    yield_event(engine, cx, start).await?;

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
    let mut request = LLMRequest::from_shared(model.clone(), messages);
    request.max_tokens = max_output_tokens;
    let prompt_tokens =
        estimate_request_prompt_tokens_from(&request, &rc, estimate.uncalibrated + system_tokens);
    let request = fit_request_to_prompt_tokens(request, &rc, prompt_tokens).map_err(|e| {
        TurnError::unbuilt(
            "stream",
            format!("a request that does not fit the window: {e}"),
        )
    })?;

    let llm = cx.ports().llm.clone();
    let mut stream = cancellable_task(cx.cancel(), llm.stream_with_tools(cx, request)).await??;
    let mut text = String::new();
    let mut open: Option<i64> = None;
    let mut stop_reason: Option<String> = None;
    let mut kind: Option<crate::ports::llm::StreamKind> = None;
    loop {
        let item = cancellable_task(cx.cancel(), stream.next(cx)).await??;
        let Some(item) = item else { break };
        // The first item decides the kind (`query.py:13650-13665`).
        let k = item.kind();
        if *kind.get_or_insert(k) != k {
            continue;
        }
        match item {
            StreamItem::Event(ev) => match ev.name.as_str() {
                "message_start" | "content_block_stop" => {}
                "content_block_start" => {
                    let kind = ev
                        .payload
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("text");
                    if kind != "text" {
                        return Err(TurnError::unbuilt("stream", format!("a {kind} block")));
                    }
                }
                "content_block_delta" => {
                    let delta = ev.payload.get("text").and_then(Value::as_str).unwrap_or("");
                    text_delta(engine, cx, &mut open, &mut text, delta).await?;
                }
                "usage" => add_usage(engine, cx, &ev.payload),
                "message_stop" => {
                    stop_reason = ev
                        .payload
                        .get("stop_reason")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Some(Value::Object(u)) = ev.payload.get("usage") {
                        add_usage(engine, cx, u);
                    }
                }
                other => {
                    return Err(TurnError::unbuilt(
                        "stream",
                        format!("the provider event {other:?}"),
                    ));
                }
            },
            StreamItem::Delta(d) => match d.kind {
                ProviderDeltaKind::Text => {
                    text_delta(
                        engine,
                        cx,
                        &mut open,
                        &mut text,
                        d.content.as_deref().unwrap_or(""),
                    )
                    .await?;
                    if let Some(u) = &d.usage {
                        add_usage(engine, cx, u);
                    }
                }
                ProviderDeltaKind::Finish => {
                    stop_reason = Some(match d.finish_reason.map(|f| f.as_str().to_string()) {
                        Some(f) if f == "stop" => StopReason::EndTurn.as_str().to_string(),
                        Some(f) => f,
                        None => StopReason::EndTurn.as_str().to_string(),
                    });
                    if let Some(u) = &d.usage {
                        add_usage(engine, cx, u);
                    }
                }
                other => return Err(TurnError::unbuilt("stream", format!("a {other:?} delta"))),
            },
        }
    }
    let stop_reason = stop_reason.unwrap_or_else(|| StopReason::EndTurn.as_str().to_string());
    if stop_reason != StopReason::EndTurn.as_str() {
        return Err(TurnError::unbuilt(
            "stream",
            format!("a round that stopped with {stop_reason:?}"),
        ));
    }
    if text.is_empty() {
        return Err(TurnError::unbuilt(
            "policies",
            "the empty_model_turn seam of a round that streamed no text",
        ));
    }
    if let Some(idx) = open.take() {
        let stop = turn_event(
            engine,
            EventType::ContentBlockStop,
            obj(json!({"turn_id": engine.turn_id(), "block_idx": idx, "visibility": "public"})),
        );
        yield_event(engine, cx, stop).await?;
    }
    let answer = Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::Text(TextBlock::new(text))],
    );
    engine.with_state(cx, |s| s.history.push(answer));
    Ok(())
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

fn add_usage(engine: &QueryEngine, cx: &mut CallCx, usage: &Map<String, Value>) {
    let n = |k: &str| usage.get(k).and_then(Value::as_i64).unwrap_or(0);
    let (i, o, r, c) = (
        n("input_tokens"),
        n("output_tokens"),
        n("cache_read_tokens"),
        n("cache_creation_tokens"),
    );
    engine.with_state(cx, |s| s.total_usage.add(i, o, r, c));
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
    pub const SKELETON_POLICIES: [&str; 2] = ["cancellation", "empty_completion_guard"];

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
            redrives_spent: Arc::new(move |_, _| {
                Ok(e3.with_state_host(|s| s.per_turn.empty_completion_redrive_count))
            }),
            charge_redrive: Arc::new(move |_, _| {
                e4.with_state_host(|s| s.per_turn.empty_completion_redrive_count += 1);
                Ok(())
            }),
            append_redrive_nudge: Arc::new(|_, _| {
                Err(not_built("_append_empty_completion_redrive_nudge"))
            }),
            empty_terminal: event_source(|_, _, _| {
                Box::pin(async {
                    Err(PolicyStop::Port(not_built(
                        "_emit_empty_completion_terminal",
                    )))
                })
            }),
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
        let set: Vec<Arc<dyn NativeTurnPolicy>> =
            vec![Arc::new(CancellationPolicy::new(teardown)), Arc::new(guard)];
        TurnPolicyRegistry::new(set).expect("the skeleton's policies are in TURN_POLICY_ORDER")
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
