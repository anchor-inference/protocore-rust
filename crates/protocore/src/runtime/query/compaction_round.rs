// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the turn's
//! compaction rounds.
//!
//! `_drive_turn` takes the manual `/compact` checkpoint (`query.py:2479-
//! 2519`), calibrates the estimate near the trigger
//! (`_calibrate_near_compaction_trigger`, `:5885`) and runs a pass when the
//! history is over it (`_run_compaction`, `:2856`); the loop calibrates
//! again after every tool round when per-iteration compaction is on
//! (`:4833`). What is not built is [`TurnError::Unbuilt`].

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{HistoryEstimate, obj, turn_event};
use crate::contracts::llm::{LLMObservabilityContext, LLMRequest, LlmError};
use crate::contracts::recovery::RecoveryKind;
use crate::contracts::types::{HookEvent, Message};
use crate::exec::cancel::Detach;
use crate::exec::clock::Timer;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::history::HistorySnapshot;
use crate::runtime::context::budgets::derive_budgets;
use crate::runtime::context::compaction::{
    CompactionModel, DeadlineFor, RequestRecorder, compaction_event_payload,
};
use crate::runtime::context::manager::{PassError, PassRequest};
use crate::runtime::events::types::EventType;
use crate::runtime::history_persist::history_rewrite;
use crate::runtime::loop_state::LoopState;
use crate::runtime::query_engine::state::IdleCompactionProbe;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::request_budget::near_limit;
use crate::runtime::turn_policies::{EventSink, PolicyStop};

const AREA: &str = "stream";

/// The manual checkpoint of a message that starts with `/compact`
/// (`build_checkpoint(..., reason="manual")`, `query.py:2484-2519`).
pub async fn manual_compact_checkpoint(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _latest: &Message,
) -> Result<(), TurnError> {
    Err(TurnError::unbuilt(AREA, "the manual /compact checkpoint"))
}

/// `await _calibrate_near_compaction_trigger(engine)` (`query.py:5885`):
/// near the trigger, a provider that counts requests is asked for the
/// history's real size and the calibration is set from it, so the gate that
/// runs next reads a number in the provider's tokens. `estimate` is the
/// turn's one estimate of the history (`current_prompt_tokens`). `true` when
/// the calibration was asked to move, and so the estimate is to be read
/// again.
pub async fn calibrate_near_compaction_trigger(
    engine: &QueryEngine,
    cx: &mut CallCx,
    estimate: &HistoryEstimate,
) -> Result<bool, TurnError> {
    let rc = engine.rc();
    if !rc.exact_token_count_enabled {
        return Ok(false);
    }
    let history = engine.history();
    if history.is_empty() {
        return Ok(false);
    }
    let model = engine.effective_model_name();
    if engine.with_state(cx, |s| {
        s.exact_count_model.as_deref() == Some(model.as_str())
    }) {
        // The factor already comes from a count the fit made of this turn's
        // full request.
        return Ok(false);
    }
    let budgets = derive_budgets(&rc);
    if !near_limit(
        estimate.calibrated + engine.request_overhead_tokens(),
        budgets.compaction_trigger_tokens,
        &rc,
    ) {
        return Ok(false);
    }
    // Nothing leaves the process for a provider that cannot count.
    if cx.ports().llm.request_token_counter().is_none() {
        return Ok(false);
    }
    let request = LLMRequest::from_shared(
        model,
        crate::runtime::query::request::shared_messages(&history),
    );
    let measured =
        super::stream::count_request_exactly(engine, cx, &request, &rc, estimate.calibrated)
            .await?;
    let Some(measured) = measured else {
        return Ok(false);
    };
    super::stream::calibrate_token_estimate(engine, &request, measured, true);
    Ok(true)
}

/// Where a summariser call of a batch goes when another one raised: on the
/// runtime the turn runs on, to its end (a fail-fast `gather` leaves the
/// others running).
struct OnRuntime;

impl Detach for OnRuntime {
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            drop(handle.spawn(work));
        }
    }
}

/// The engine's timer as the summariser takes it.
struct TurnTimer(Arc<Box<dyn Timer>>);

impl Timer for TurnTimer {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }
    fn sleep_until(
        &self,
        deadline: std::time::Duration,
    ) -> futures::future::BoxFuture<'static, ()> {
        self.0.sleep_until(deadline)
    }
}

/// `_suspend_proactive_compaction(engine)` (`query.py:2757`): stand the
/// summariser tiers down for a bounded stretch.
pub fn suspend_proactive_compaction(engine: &QueryEngine) {
    let manager = engine.context_manager();
    let gates = manager.rc().compaction_proactive_suspension_iterations;
    let prompt = manager.current_prompt_tokens(&history_vec(&engine.history()));
    engine.with_state_host(|s| {
        s.proactive_suspension_gates_left = gates;
        s.proactive_suspension_prompt_tokens = prompt;
        s.idle_compaction_probe = None;
    });
}

/// `_proactive_llm_tiers_allowed(engine)` (`query.py:2784`): whether this
/// gate visit may use the summariser tiers; counts the visit down.
/// `_current_prompt_tokens(engine)` (`query.py:2779`): the calibrated size
/// of the run's prompt as it stands.
pub fn current_prompt_tokens(engine: &QueryEngine) -> i64 {
    engine
        .context_manager()
        .current_prompt_tokens(&history_vec(&engine.history()))
}

/// `_lift_proactive_suspension(engine)` (`query.py:2773`).
pub fn lift_proactive_suspension(engine: &QueryEngine) {
    engine.with_state_host(|s| {
        s.proactive_suspension_gates_left = 0;
        s.proactive_suspension_prompt_tokens = 0;
        s.idle_compaction_probe = None;
    });
}

pub fn proactive_llm_tiers_allowed(engine: &QueryEngine) -> bool {
    let gates_left = engine.with_state_host(|s| s.proactive_suspension_gates_left);
    if gates_left <= 0 {
        return true;
    }
    let manager = engine.context_manager();
    let rc = manager.rc();
    let grown_past = engine.with_state_host(|s| s.proactive_suspension_prompt_tokens) as f64
        * (1.0 + rc.compaction_proactive_suspension_growth_ratio);
    if manager.current_prompt_tokens(&history_vec(&engine.history())) as f64 >= grown_past {
        lift_proactive_suspension(engine);
        return true;
    }
    engine.with_state_host(|s| {
        s.proactive_suspension_gates_left -= 1;
        if s.proactive_suspension_gates_left == 0 {
            s.idle_compaction_probe = None;
        }
    });
    false
}

/// `_proactive_pass_is_idle(engine, ...)` (`query.py:2802`): the last probe
/// found nothing on the same messages under the same constants and profile,
/// or the tiers, asked without running, find nothing.
fn proactive_pass_is_idle(
    engine: &QueryEngine,
    cx: &CallCx,
    force: bool,
    protect_tail_from_index: Option<i64>,
    llm_tiers: bool,
) -> Result<bool, TurnError> {
    proactive_pass_is_idle_by(engine, force, protect_tail_from_index, llm_tiers, |host| {
        Ok(host.host_has_proactive_work(cx, force, protect_tail_from_index, llm_tiers)?)
    })
}

/// `proactive_pass_is_idle` with the host's `has_proactive_work` asked
/// through `host_probe` when the turn reaches compaction through the host's
/// manager (`EngineHost::host_manager`).
pub fn proactive_pass_is_idle_by(
    engine: &QueryEngine,
    force: bool,
    protect_tail_from_index: Option<i64>,
    llm_tiers: bool,
    host_probe: impl FnOnce(&dyn crate::runtime::query_engine::EngineHost) -> Result<bool, TurnError>,
) -> Result<bool, TurnError> {
    let history = engine.history();
    let manager = engine.context_manager();
    let rc = manager.rc();
    let profile = (force, protect_tail_from_index, llm_tiers);
    let same = engine.with_state_host(|s| {
        s.idle_compaction_probe.as_ref().is_some_and(|probe| {
            probe.key == profile
                && Arc::ptr_eq(&probe.rc, &rc)
                && probe.history.len() == history.len()
                && (0..history.len()).all(|i| {
                    match (probe.history.get_shared(i), history.get_shared(i)) {
                        (Some(seen), Some(current)) => Arc::ptr_eq(seen, current),
                        _ => false,
                    }
                })
        })
    });
    if same {
        return Ok(true);
    }
    let has_work = match host_manager(engine) {
        Some(host) => host_probe(host.as_ref().as_ref())?,
        None => {
            let state = engine.with_state_host(|s| s.compaction_state.clone());
            let messages = history_vec(&history);
            manager
                .has_proactive_work(&messages, &state, force, protect_tail_from_index, llm_tiers)
                .map_err(|e| TurnError::Internal(e.to_string()))?
        }
    };
    if has_work {
        engine.with_state_host(|s| s.idle_compaction_probe = None);
        return Ok(false);
    }
    let messages_len = history.len();
    engine.with_state_host(|s| {
        s.idle_compaction_probe = Some(IdleCompactionProbe {
            key: profile,
            rc,
            history,
        });
    });
    tracing::warn!(
        target: "protocore.runtime.query",
        "DIAG compaction.nothing_eligible run={} force={} llm_tiers={} messages={}",
        engine.config().run_id,
        py_bool(force),
        py_bool(llm_tiers),
        messages_len
    );
    Ok(true)
}

fn py_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

fn history_vec(history: &HistorySnapshot) -> Vec<Arc<Message>> {
    (0..history.len())
        .filter_map(|i| history.get_shared(i).cloned())
        .collect()
}

/// `_unload_tools_over_cap(engine, reason=...)` (`query.py:11500`): the
/// catalogue is written again with the rules of the groups still loaded,
/// and the least recently used discovered tools over the cap are unloaded.
pub fn unload_tools_over_cap(engine: &QueryEngine, reason: &str) {
    engine.with_state_host(|s| s.deferral.note_prompt_prefix_restarted());
    let evicted = engine.context_manager().evict_discovered_tools();
    if !evicted.is_empty() {
        tracing::info!(
            target: "protocore.runtime.query",
            "DIAG query.discovered_tools.evicted run={} reason={} tools={}",
            engine.config().run_id,
            reason,
            evicted.join(",")
        );
    }
}

/// The summariser model of a pass (`compaction_call(..., model_name=...,
/// observability=..., record_request=...)`, `query.py:2984-2998`): the
/// manager's summariser, the run's model, the `structured`/`compaction`
/// observability and every request manifested as `compaction_summary`.
fn compaction_model(engine: &QueryEngine, cx: &CallCx) -> Option<CompactionModel> {
    let manager = engine.context_manager();
    let llm = manager.compaction_llm()?;
    let config = engine.config();
    // A summariser ladder's whole exchange is one call per rung and one for
    // the fallback (`SummariserLadder.deadline_for`).
    let rungs = cx.ports().compaction_providers.len();
    let deadline_for: Option<DeadlineFor> = (rungs > 0)
        .then(|| Arc::new(move |per_call: f64| Ok(per_call * (rungs + 1) as f64)) as DeadlineFor);
    let recorder_engine = engine.clone();
    let record_request: RequestRecorder = Arc::new(move |cx: &CallCx, request: LLMRequest| {
        let engine = recorder_engine.clone();
        let cx = cx.fork();
        crate::ports::native(async move {
            super::stream::manifest_request(&engine, &cx, &request, "compaction_summary")
                .await
                .map_err(PortError::from)
        })
    });
    Some(CompactionModel {
        llm,
        deadline_for,
        model_name: engine.effective_model_name(),
        observability: Some(LLMObservabilityContext {
            tenant_id: Some(config.tenant_id.clone()),
            run_id: Some(config.run_id.clone()),
            parent_run_id: config.parent_run_id.clone(),
            session_id: Some(config.session_id.clone()),
            principal_id: None,
            agent_id: config.subagent_id.clone(),
            call_purpose: Some("structured".into()),
            call_category: Some("compaction".into()),
            cache_key: config.cache_key.clone(),
        }),
        record_request: Some(record_request),
        prompts: manager.prompts().cloned(),
        timer: Arc::new(TurnTimer(engine.timer())),
        detach: Arc::new(OnRuntime),
    })
}

/// `async for evt in _run_compaction(engine, force=..., reason=...)`
/// (`query.py:2856-3093`): one proactive compaction attempt, between
/// `compacting` and back to `running`.
pub async fn run_compaction(
    engine: &QueryEngine,
    cx: &mut CallCx,
    force: bool,
    reason: &str,
) -> Result<(), TurnError> {
    run_compaction_protecting(engine, cx, force, reason, None).await
}

/// [`run_compaction`] with `protect_tail_from_index` (the per-iteration
/// gate's in-flight tool batch), its events yielded by the turn.
pub async fn run_compaction_protecting(
    engine: &QueryEngine,
    cx: &mut CallCx,
    force: bool,
    reason: &str,
    protect_tail_from_index: Option<i64>,
) -> Result<(), TurnError> {
    let mut sink = super::policies::TurnSink::new(engine, cx);
    let ran = run_compaction_into(
        engine,
        cx,
        force,
        reason,
        protect_tail_from_index,
        &mut sink,
    )
    .await;
    sink.finish(ran)
}

/// `_run_compaction(engine, force=..., reason=..., protect_tail_from_index=...)`
/// (`query.py:2856-3093`) as a policy's compactor: the same pass, its events
/// handed to `out` (the per-iteration gate reads the tokens off the
/// `compaction_completed` that goes by).
pub async fn run_compaction_into(
    engine: &QueryEngine,
    cx: &CallCx,
    force: bool,
    reason: &str,
    protect_tail_from_index: Option<i64>,
    out: &mut dyn EventSink,
) -> Result<(), PolicyStop> {
    let llm_tiers = proactive_llm_tiers_allowed(engine);
    if proactive_pass_is_idle(engine, cx, force, protect_tail_from_index, llm_tiers)
        .map_err(PolicyStop::from)?
    {
        return Ok(());
    }
    move_to_out(
        engine,
        out,
        LoopState::Compacting,
        &format!("compaction_triggered:{reason}"),
    )
    .await?;

    let manager = engine.context_manager();
    let rc = manager.rc();
    let budgets = derive_budgets(&rc);
    let tokens_before = manager.current_prompt_tokens(&history_vec(&engine.history()));
    super::persist_history(engine, cx).map_err(PolicyStop::from)?;
    let history_before_pass = engine.history();
    out.emit(turn_event(
        engine,
        EventType::CompactionStarted,
        obj(json!({
            "reason": reason,
            "tokens_before": tokens_before,
            "trigger_threshold": budgets.compaction_trigger_tokens,
            "configured_trigger_tokens": budgets.configured_trigger_tokens,
            "trigger_limited_by": budgets.trigger_limited_by,
            "emergency_threshold": budgets.compaction_emergency_tokens,
            "history_messages": history_before_pass.len(),
            "holds_settled": engine.rc().run_settled_enabled,
        })),
    ))
    .await?;

    let mut payload = Map::new();
    payload.insert("reason".into(), Value::from(reason));
    let (pre_compact, pre_compact_evt) =
        super::fire_lifecycle(engine, cx, HookEvent::PreCompact, payload)
            .await
            .map_err(PolicyStop::from)?;
    if let Some(evt) = pre_compact_evt {
        out.emit(evt).await?;
    }
    if !pre_compact.allowed() {
        out.emit(turn_event(
            engine,
            EventType::HookFired,
            obj(json!({
                "hook": HookEvent::CompactionRollback.as_str(),
                "decision": pre_compact.verdict.as_str(),
                "reason": pre_compact.reason,
            })),
        ))
        .await?;
        return move_to_out(
            engine,
            out,
            LoopState::Running,
            "compaction_refused_by_hook",
        )
        .await;
    }

    let model = compaction_model(engine, cx);
    let request = PassRequest {
        tenant_id: engine.config().tenant_id.clone(),
        protect_tail_from_index,
        llm_tiers,
        overhead_tokens: engine.request_overhead_tokens(),
        reactive: false,
    };
    let outcome = if let Some(host) = host_manager(engine) {
        host_pass(engine, cx, host, force, &request, model.as_ref())
            .await
            .map_err(PolicyStop::from)?
    } else {
        let mut history = history_vec(&history_before_pass);
        let mut state = engine.with_state_host(|s| s.compaction_state.clone());
        let outcome = if force {
            manager
                .force_compaction(cx, &mut history, &mut state, model.as_ref(), &request)
                .await
        } else {
            manager
                .run_compaction(cx, &mut history, &mut state, model.as_ref(), &request)
                .await
        };
        // The pass works on the engine's own list and state (`history=engine.
        // history`, `compaction_state=engine.compaction_state`).
        write_back(engine, &history_before_pass, &history, state);
        outcome
    };

    let attempt = match outcome {
        Ok(attempt) => attempt,
        Err(PassError::Port(error)) => return Err(PolicyStop::from(TurnError::from(error))),
        Err(PassError::Exhausted { message, .. }) => {
            let mut payload = Map::new();
            payload.insert("reason".into(), Value::from(reason));
            payload.insert("error".into(), Value::from(message.clone()));
            let (_, rollback_evt) =
                super::fire_lifecycle(engine, cx, HookEvent::CompactionRollback, payload)
                    .await
                    .map_err(PolicyStop::from)?;
            if let Some(evt) = rollback_evt {
                out.emit(evt).await?;
            }
            suspend_proactive_compaction(engine);
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG compaction.proactive_suspended run={} reason={} err={}",
                engine.config().run_id,
                reason,
                message
            );
            return move_to_out(
                engine,
                out,
                LoopState::Running,
                "compaction_exhausted_proactive_suspended",
            )
            .await;
        }
    };

    engine.with_state_host(|s| s.proactive_compaction_attempted_for_next_message = true);
    unload_tools_over_cap(engine, reason);
    let mut completed = compaction_event_payload(&attempt, reason);
    completed.extend(history_rewrite(&history_before_pass, &engine.history()));
    out.emit(turn_event(
        engine,
        EventType::CompactionCompleted,
        completed,
    ))
    .await?;
    let mut payload = Map::new();
    payload.insert("reason".into(), Value::from(reason));
    payload.insert("tokens_before".into(), Value::from(attempt.tokens_before));
    payload.insert("tokens_after".into(), Value::from(attempt.tokens_after));
    let (_, commit_evt) = super::fire_lifecycle(engine, cx, HookEvent::CompactionCommit, payload)
        .await
        .map_err(PolicyStop::from)?;
    if let Some(evt) = commit_evt {
        out.emit(evt).await?;
    }
    let mut payload = Map::new();
    payload.insert("reason".into(), Value::from(reason));
    let (_, after_evt) = super::fire_lifecycle(engine, cx, HookEvent::PostCompact, payload)
        .await
        .map_err(PolicyStop::from)?;
    if let Some(evt) = after_evt {
        out.emit(evt).await?;
    }
    // `commit_usage(engine, kind="compaction", ...)`.
    let spent = super::usage(
        "compaction",
        attempt.tokens_before,
        attempt.tokens_after,
        true,
    );
    if let Some(evt) = super::commit_usage(engine, cx, spent).map_err(PolicyStop::from)? {
        out.emit(evt).await?;
    }
    // The diagnostic scalar describes the request before the rewrite.
    engine.with_state_host(|s| s.last_observed_prompt_tokens = 0);
    super::persist_snapshot(engine, cx)
        .await
        .map_err(PolicyStop::from)?;
    move_to_out(engine, out, LoopState::Running, "compaction_completed").await
}

// ---- the reactive path ---------------------------------------------------

/// `_context_overflow_rejected_wire_cap(engine, exc)` (`query.py`): the
/// output cap the rejected request went out with.
pub fn rejected_wire_cap(engine: &QueryEngine, exc: &LlmError) -> Option<i64> {
    let rejected = engine.with_state_host(|s| s.last_fitted_request_max_tokens)?;
    Some(match exc.requested_output_tokens() {
        Some(requested) => rejected.min(requested),
        None => rejected,
    })
}

/// `_context_overflow_retry_cap(engine, exc)`: the smaller cap to retry
/// with, inside what the provider said is left.
pub fn retry_cap(engine: &QueryEngine, exc: &LlmError) -> Option<i64> {
    let rejected = rejected_wire_cap(engine, exc)?;
    let rc = engine.rc();
    let mut retry = (rejected as f64 * rc.context_overflow_retry_output_ratio) as i64;
    if let (Some(window), Some(input)) = (exc.context_window(), exc.input_tokens()) {
        let provider_safe_output = window - input - rc.request_context_safety_tokens;
        if provider_safe_output > 0 {
            retry = retry.min(provider_safe_output);
        }
    }
    Some(retry)
}

/// `_calibrate_from_context_rejection(engine, exc)`: raise the estimate
/// factor to the floor a provider's rejection proves; a refusal the loop
/// made itself, before anything was sent, proves nothing.
pub fn calibrate_from_context_rejection(engine: &QueryEngine, exc: &LlmError) {
    let Some((model_name, raw)) = engine.with_state_host(|s| s.last_dispatched_prompt.clone())
    else {
        return;
    };
    let rc = engine.rc();
    let bound_model = engine.with_state_host(|s| s.token_estimate_calibration_model.clone());
    if !rc.token_estimate_calibration_enabled
        || raw <= 0
        || model_name != engine.effective_model_name()
        || bound_model != model_name
    {
        return;
    }
    let floor_tokens = match exc.input_tokens() {
        Some(input) if input > 0 => input,
        _ => {
            let window = exc
                .context_window()
                .filter(|w| *w != 0)
                .unwrap_or(rc.model_context_window);
            let reserved = match rejected_wire_cap(engine, exc) {
                Some(cap) if rc.provider_reserves_output_in_context_window => cap,
                _ => 0,
            };
            window - reserved + 1
        }
    };
    let floor_factor = super::stream::py_round3((floor_tokens as f64 / raw as f64).clamp(1.0, 4.0));
    let current = rc.token_estimate_calibration;
    if floor_factor <= current {
        return;
    }
    tracing::warn!(
        target: "protocore.runtime.query",
        "DIAG request_budget.rejection_floor run={} model={} raw_estimate={} prompt_at_least={} \
         calibration={:.3}->{:.3}",
        engine.config().run_id,
        model_name,
        raw,
        floor_tokens,
        current,
        floor_factor
    );
    engine.set_token_estimate_calibration(floor_factor, &model_name);
}

/// A state change emitted to the policy's sink.
async fn move_to_out(
    engine: &QueryEngine,
    out: &mut dyn EventSink,
    to: LoopState,
    reason: &str,
) -> Result<(), PolicyStop> {
    let from = engine.state();
    engine.transition_to(to).map_err(PolicyStop::from)?;
    out.emit(super::state_change(engine, from, to, reason))
        .await?;
    Ok(())
}

/// `_handle_context_window_exceeded(engine, exc)` (`query.py:5956-6152`):
/// one reactive compaction and bounded, strictly smaller output caps.
pub async fn handle_context_window_exceeded(
    engine: &QueryEngine,
    cx: &CallCx,
    raised: &PortError,
    out: &mut dyn EventSink,
) -> Result<(), PolicyStop> {
    let exc = crate::runtime::loop_strategies::llm_error_of(raised).unwrap_or_else(|| {
        LlmError::context_window_exceeded(raised.raised().message().to_owned(), None, None, None)
    });
    calibrate_from_context_rejection(engine, &exc);
    let rc = engine.rc();
    let retry_max_tokens = retry_cap(engine, &exc);
    let rejected = rejected_wire_cap(engine, &exc);
    let measured_retry_fits = match (exc.context_window(), exc.input_tokens(), retry_max_tokens) {
        (Some(window), Some(input), Some(retry)) => input + retry <= window,
        _ => false,
    };
    let (corrective, reactive_attempted, attempted) = engine.with_state_host(|s| {
        (
            s.context_overflow_corrective_retry_count,
            s.reactive_compaction_attempted_for_current_turn,
            s.compaction_attempted_for_current_turn,
        )
    });
    let attempts_exhausted = corrective >= rc.context_overflow_retry_max_attempts;
    let retry_strictly_shrinks = match (retry_max_tokens, rejected) {
        (Some(retry), Some(rejected)) => retry >= 1 && retry < rejected,
        _ => false,
    };

    if (reactive_attempted && (attempts_exhausted || !retry_strictly_shrinks))
        || !super::recovery::draw_recovery(engine, cx, RecoveryKind::ContextOverflow)
            .map_err(PolicyStop::Port)?
    {
        return super::emit_llm_terminal(engine, raised, "llm_context_window_exceeded", out).await;
    }

    let corrective_retry = |engine: &QueryEngine| {
        engine.with_state_host(|s| {
            s.context_overflow_retry_max_tokens = retry_max_tokens;
            s.context_overflow_corrective_retry_count += 1;
        });
    };
    if retry_strictly_shrinks
        && corrective == 0
        && !attempted
        && exc.requested_output_tokens().is_some()
        && measured_retry_fits
    {
        corrective_retry(engine);
        let state = engine.state();
        out.emit(super::state_change(
            engine,
            state,
            state,
            "context_overflow_corrective_retry",
        ))
        .await?;
        return Ok(());
    }
    // Only a reactive pass counts: a proactive one ran the routine profile.
    if reactive_attempted {
        corrective_retry(engine);
        let state = engine.state();
        out.emit(super::state_change(
            engine,
            state,
            state,
            "context_overflow_corrective_retry",
        ))
        .await?;
        return Ok(());
    }
    if retry_strictly_shrinks {
        corrective_retry(engine);
    }
    // A request has been refused: the evidence a suspended proactive gate
    // and a no-gain backoff were waiting for.
    engine.with_state_host(|s| {
        s.compaction_attempted_for_current_turn = true;
        s.reactive_compaction_attempted_for_current_turn = true;
        s.proactive_suspension_gates_left = 0;
        s.proactive_suspension_prompt_tokens = 0;
        s.idle_compaction_probe = None;
        s.compaction_backoff_left = 0;
    });
    move_to_out(engine, out, LoopState::Compacting, "reactive_413").await?;

    let manager = engine.context_manager();
    let manager_rc = manager.rc();
    let budgets = derive_budgets(&manager_rc);
    let tokens_before = manager.current_prompt_tokens(&history_vec(&engine.history()));
    super::persist_history(engine, cx).map_err(PolicyStop::from)?;
    let history_before_pass = engine.history();
    out.emit(turn_event(
        engine,
        EventType::CompactionStarted,
        obj(json!({
            "reason": REACTIVE_REASON,
            "tokens_before": tokens_before,
            "trigger_threshold": budgets.compaction_trigger_tokens,
            "configured_trigger_tokens": budgets.configured_trigger_tokens,
            "trigger_limited_by": budgets.trigger_limited_by,
            "history_messages": history_before_pass.len(),
            "holds_settled": rc.run_settled_enabled,
        })),
    ))
    .await?;

    // The reactive pass records no summariser request (`query.py:6060-6072`
    // passes no `record_request`).
    let model = compaction_model(engine, cx).map(|m| CompactionModel {
        record_request: None,
        ..m
    });
    let request = PassRequest {
        tenant_id: engine.config().tenant_id.clone(),
        protect_tail_from_index: None,
        llm_tiers: true,
        overhead_tokens: engine.request_overhead_tokens(),
        reactive: true,
    };
    let outcome = if let Some(host) = host_manager(engine) {
        host_pass(engine, cx, host, true, &request, model.as_ref())
            .await
            .map_err(PolicyStop::from)?
    } else {
        let mut history = history_vec(&history_before_pass);
        let mut state = engine.with_state_host(|s| s.compaction_state.clone());
        let outcome = manager
            .force_compaction(cx, &mut history, &mut state, model.as_ref(), &request)
            .await;
        write_back(engine, &history_before_pass, &history, state);
        outcome
    };
    let attempt = match outcome {
        Ok(attempt) => attempt,
        Err(PassError::Port(error)) => return Err(PolicyStop::Port(error)),
        Err(PassError::Exhausted { message, .. }) => {
            if retry_strictly_shrinks && !attempts_exhausted {
                // History cannot be rewritten further, but the output cap
                // can still shrink: the ladder is the recovery left.
                engine.with_state_host(|s| s.last_observed_prompt_tokens = 0);
                return move_to_out(
                    engine,
                    out,
                    LoopState::Running,
                    "reactive_413_compaction_exhausted_retry",
                )
                .await;
            }
            // The death-spiral guard, set before the state transition.
            let skip = rc.skip_terminal_hooks_on_llm_error;
            engine.with_state_host(|s| s.skip_terminal_hooks = skip);
            move_to_out(
                engine,
                out,
                LoopState::Failed,
                "reactive_413_compaction_exhausted",
            )
            .await?;
            out.emit(turn_event(
                engine,
                EventType::Error,
                obj(json!({
                    "kind": "llm_context_window_exceeded",
                    "message": message,
                    "primary_error": raised.raised().message(),
                })),
            ))
            .await?;
            out.emit(turn_event(
                engine,
                EventType::MessageStop,
                obj(json!({
                    "turn_id": engine.turn_id(),
                    "stop_reason": "error",
                })),
            ))
            .await?;
            return Ok(());
        }
    };
    unload_tools_over_cap(engine, REACTIVE_REASON);
    let mut completed = compaction_event_payload(&attempt, REACTIVE_REASON);
    completed.extend(history_rewrite(&history_before_pass, &engine.history()));
    out.emit(turn_event(
        engine,
        EventType::CompactionCompleted,
        completed,
    ))
    .await?;
    // `force_compaction` was called directly, not through `_run_compaction`:
    // the diagnostic scalar describes the request before the rewrite.
    engine.with_state_host(|s| s.last_observed_prompt_tokens = 0);
    super::persist_snapshot(engine, cx)
        .await
        .map_err(PolicyStop::from)?;
    move_to_out(
        engine,
        out,
        LoopState::Running,
        "reactive_413_compaction_completed",
    )
    .await
}

/// The reason of the reactive pass.
const REACTIVE_REASON: &str = "reactive_413";

/// The engine's host when the turn reaches compaction through the host's
/// manager (settled when the turn opened, `EngineHost::host_manager`).
fn host_manager(
    engine: &QueryEngine,
) -> Option<Arc<Box<dyn crate::runtime::query_engine::EngineHost>>> {
    engine.host().filter(|host| host.host_manager())
}

/// A pass through the host's manager (`compaction_call(history=engine.history,
/// compaction_state=engine.compaction_state, ...)`): the manager works on the
/// engine's own list and state, so nothing is written back here. The
/// summariser's requests are the manager's to record; a run with a request
/// manifest sink would lose them, so it stops loudly instead.
async fn host_pass(
    engine: &QueryEngine,
    cx: &CallCx,
    host: Arc<Box<dyn crate::runtime::query_engine::EngineHost>>,
    force: bool,
    request: &PassRequest,
    model: Option<&crate::runtime::context::compaction::CompactionModel>,
) -> Result<Result<crate::runtime::context::compaction::CompactionAttempt, PassError>, TurnError> {
    if engine.config().request_manifest_sink.is_some() {
        return Err(TurnError::unbuilt(
            AREA,
            "a compaction pass through the host's manager with a request manifest sink",
        ));
    }
    let call = crate::runtime::query_engine::HostPassCall {
        force,
        reactive: request.reactive,
        tenant_id: request.tenant_id.clone(),
        model_name: engine.effective_model_name(),
        observability: model.and_then(|m| m.observability.clone()),
        protect_tail_from_index: request.protect_tail_from_index,
        llm_tiers: request.llm_tiers,
        overhead_tokens: request.overhead_tokens,
    };
    Ok(match host.host_compaction_pass(cx, call).await {
        Ok(Ok(attempt)) => Ok(attempt),
        Ok(Err((message, cause))) => Err(PassError::Exhausted { message, cause }),
        Err(error) => Err(PassError::Port(error)),
    })
}

/// What a pass wrote stays on the engine, whatever it ended with: the
/// history when it changed, and the state.
fn write_back(
    engine: &QueryEngine,
    before: &HistorySnapshot,
    history: &[Arc<Message>],
    state: crate::runtime::context::compaction::CompactionState,
) {
    let unchanged = history.len() == before.len()
        && history
            .iter()
            .enumerate()
            .all(|(i, m)| before.get_shared(i).is_some_and(|b| Arc::ptr_eq(b, m)));
    if !unchanged {
        engine.set_history(history.iter().cloned().collect());
    }
    engine.with_state_host(|s| s.compaction_state = state);
}
