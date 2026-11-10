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

use super::{HistoryEstimate, obj, turn_event, yield_event};
use crate::contracts::llm::{LLMObservabilityContext, LLMRequest};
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
/// an exact count of the request near the trigger, by a provider that
/// counts requests; nothing to calibrate otherwise. `estimate` is the
/// turn's one estimate of the history.
pub async fn calibrate_near_compaction_trigger(
    engine: &QueryEngine,
    cx: &mut CallCx,
    estimate: &HistoryEstimate,
) -> Result<(), TurnError> {
    let rc = engine.rc();
    if !rc.exact_token_count_enabled || engine.history().is_empty() {
        return Ok(());
    }
    let budgets = derive_budgets(&rc);
    if near_limit(estimate.calibrated, budgets.compaction_trigger_tokens, &rc)
        && cx.ports().llm.request_token_counter().is_some()
    {
        return Err(TurnError::unbuilt(
            AREA,
            "_calibrate_near_compaction_trigger with a provider that counts requests",
        ));
    }
    Ok(())
}

/// The latch a completed proactive pass sets for the next assistant message
/// (`_proactive_compaction_attempted_for_next_message`, `query.py:3036`),
/// which the loop turns into `_compaction_attempted_for_current_turn` for
/// the reactive path (`:3646-3651`). Not in `_REARM_PRESERVED_ATTRS`: an
/// engine slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompactionLatches {
    pub proactive_attempted_for_next_message: bool,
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
fn suspend_proactive_compaction(engine: &QueryEngine) {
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
fn proactive_llm_tiers_allowed(engine: &QueryEngine) -> bool {
    let gates_left = engine.with_state_host(|s| s.proactive_suspension_gates_left);
    if gates_left <= 0 {
        return true;
    }
    let manager = engine.context_manager();
    let rc = manager.rc();
    let grown_past = engine.with_state_host(|s| s.proactive_suspension_prompt_tokens) as f64
        * (1.0 + rc.compaction_proactive_suspension_growth_ratio);
    if manager.current_prompt_tokens(&history_vec(&engine.history())) as f64 >= grown_past {
        // `_lift_proactive_suspension(engine)`.
        engine.with_state_host(|s| {
            s.proactive_suspension_gates_left = 0;
            s.proactive_suspension_prompt_tokens = 0;
            s.idle_compaction_probe = None;
        });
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
    force: bool,
    protect_tail_from_index: Option<i64>,
    llm_tiers: bool,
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
    let state = engine.with_state_host(|s| s.compaction_state.clone());
    let messages = history_vec(&history);
    let has_work = manager
        .has_proactive_work(&messages, &state, force, protect_tail_from_index, llm_tiers)
        .map_err(|e| TurnError::Internal(e.to_string()))?;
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
fn unload_tools_over_cap(engine: &QueryEngine, reason: &str) {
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
                .map_err(|error| match error {
                    TurnError::Port(port) => port,
                    other => PortError::exception(["builtins.RuntimeError"], other.to_string()),
                })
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

/// A state change of the pass: the transition, then its event.
async fn move_to(
    engine: &QueryEngine,
    cx: &mut CallCx,
    to: LoopState,
    reason: &str,
) -> Result<(), TurnError> {
    let from = engine.state();
    engine.transition_to(to)?;
    let evt = super::state_change(engine, from, to, reason);
    yield_event(engine, cx, evt).await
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
/// gate's in-flight tool batch).
pub async fn run_compaction_protecting(
    engine: &QueryEngine,
    cx: &mut CallCx,
    force: bool,
    reason: &str,
    protect_tail_from_index: Option<i64>,
) -> Result<(), TurnError> {
    let llm_tiers = proactive_llm_tiers_allowed(engine);
    if proactive_pass_is_idle(engine, force, protect_tail_from_index, llm_tiers)? {
        return Ok(());
    }
    move_to(
        engine,
        cx,
        LoopState::Compacting,
        &format!("compaction_triggered:{reason}"),
    )
    .await?;

    let manager = engine.context_manager();
    let rc = manager.rc();
    let budgets = derive_budgets(&rc);
    let tokens_before = manager.current_prompt_tokens(&history_vec(&engine.history()));
    super::persist_history(engine)?;
    let history_before_pass = engine.history();
    let started = turn_event(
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
    );
    yield_event(engine, cx, started).await?;

    let mut payload = Map::new();
    payload.insert("reason".into(), Value::from(reason));
    let (pre_compact, pre_compact_evt) =
        super::fire_lifecycle(engine, cx, HookEvent::PreCompact, payload).await?;
    if let Some(evt) = pre_compact_evt {
        yield_event(engine, cx, evt).await?;
    }
    if !pre_compact.allowed() {
        let evt = turn_event(
            engine,
            EventType::HookFired,
            obj(json!({
                "hook": HookEvent::CompactionRollback.as_str(),
                "decision": pre_compact.verdict.as_str(),
                "reason": pre_compact.reason,
            })),
        );
        yield_event(engine, cx, evt).await?;
        return move_to(engine, cx, LoopState::Running, "compaction_refused_by_hook").await;
    }

    let model = compaction_model(engine, cx);
    let request = PassRequest {
        tenant_id: engine.config().tenant_id.clone(),
        protect_tail_from_index,
        llm_tiers,
        overhead_tokens: engine.request_overhead_tokens(),
        reactive: false,
    };
    let mut history = history_vec(&history_before_pass);
    let mut state = engine.with_state(cx, |s| s.compaction_state.clone());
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
    // history`, `compaction_state=engine.compaction_state`): what it wrote
    // stays, whatever it ended with.
    let unchanged = history.len() == history_before_pass.len()
        && history.iter().enumerate().all(|(i, m)| {
            history_before_pass
                .get_shared(i)
                .is_some_and(|b| Arc::ptr_eq(b, m))
        });
    if !unchanged {
        engine.set_history(history.iter().cloned().collect());
    }
    engine.with_state(cx, |s| s.compaction_state = state);

    let attempt = match outcome {
        Ok(attempt) => attempt,
        Err(PassError::Port(error)) => return Err(error.into()),
        Err(PassError::Exhausted { message, .. }) => {
            let mut payload = Map::new();
            payload.insert("reason".into(), Value::from(reason));
            payload.insert("error".into(), Value::from(message.clone()));
            let (_, rollback_evt) =
                super::fire_lifecycle(engine, cx, HookEvent::CompactionRollback, payload).await?;
            if let Some(evt) = rollback_evt {
                yield_event(engine, cx, evt).await?;
            }
            suspend_proactive_compaction(engine);
            tracing::warn!(
                target: "protocore.runtime.query",
                "DIAG compaction.proactive_suspended run={} reason={} err={}",
                engine.config().run_id,
                reason,
                message
            );
            return move_to(
                engine,
                cx,
                LoopState::Running,
                "compaction_exhausted_proactive_suspended",
            )
            .await;
        }
    };

    engine
        .slots()
        .with_unwitnessed(|l: &mut CompactionLatches| {
            l.proactive_attempted_for_next_message = true;
        });
    unload_tools_over_cap(engine, reason);
    let mut completed = compaction_event_payload(&attempt, reason);
    completed.extend(history_rewrite(&history_before_pass, &engine.history()));
    let evt = turn_event(engine, EventType::CompactionCompleted, completed);
    yield_event(engine, cx, evt).await?;
    let mut payload = Map::new();
    payload.insert("reason".into(), Value::from(reason));
    payload.insert("tokens_before".into(), Value::from(attempt.tokens_before));
    payload.insert("tokens_after".into(), Value::from(attempt.tokens_after));
    let (_, commit_evt) =
        super::fire_lifecycle(engine, cx, HookEvent::CompactionCommit, payload).await?;
    if let Some(evt) = commit_evt {
        yield_event(engine, cx, evt).await?;
    }
    let mut payload = Map::new();
    payload.insert("reason".into(), Value::from(reason));
    let (_, after_evt) = super::fire_lifecycle(engine, cx, HookEvent::PostCompact, payload).await?;
    if let Some(evt) = after_evt {
        yield_event(engine, cx, evt).await?;
    }
    // `commit_usage(engine, kind="compaction", ...)`.
    if let Some(evt) = super::commit_usage(engine)? {
        yield_event(engine, cx, evt).await?;
    }
    // The diagnostic scalar describes the request before the rewrite.
    engine.with_state(cx, |s| s.last_observed_prompt_tokens = 0);
    super::persist_snapshot(engine, cx).await?;
    move_to(engine, cx, LoopState::Running, "compaction_completed").await
}
