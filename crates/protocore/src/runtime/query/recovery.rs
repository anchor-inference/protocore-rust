// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ ea08fcd: what the turn does
//! after a stream attempt that failed or came back unusable.
//!
//! The turn's loop (`super::stream_one_assistant_message`) calls these at
//! the points the reference calls them: the partial of a failed attempt
//! into the transcript (`query.py:3806`), the context rebuilt after a
//! recovery (every `rebuild_context` of a restart), the guard of the
//! output-cap recovery (`query.py:3851`). The primitives the core's turn
//! policies are built from (`_CORE_TURN_POLICIES`, `query.py:13710`) are
//! made here, one factory per primitive, so the area builds them without
//! touching the loop. What is not built is [`TurnError::Unbuilt`] or an
//! `UnbuiltError` raised through the policy, never another answer.

use std::sync::Arc;

use super::RoundContext;
use super::stream::{StreamAttemptResult, split_answer_text_blocks};
use serde_json::{Map, Value};

use super::terminal::LOGGER;
use crate::contracts::recovery::RecoveryKind;
use crate::contracts::turn_policy::TurnCallback;
use crate::contracts::types::{
    ContentBlock, Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_REASONING_CUT,
    SYNTHETIC_RECOVERY_THINKING_CONTINUE, TextBlock, ToolUseBlock,
};
use crate::json_utils::encode::{DumpOptions, dumps_serde};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::turn_policies::empty_model_turn::{
    ContinuePromptEvent, ReasoningCutEvent, ReasoningCutStep,
};
use crate::runtime::turn_policies::provider_failure::{
    BackoffWait, ChainAdvance, ContextOverflowRecovery, CurrentRung, FallbackAnnouncer,
    ModelChange, ModelChangeAnnouncer, RetryAnnouncer,
};
use crate::runtime::turn_policies::{HistoryAppender, RunPredicate};

/// `_persist_partial_attempt_to_history(engine, stream_result)`
/// (`query.py:3315-3366`): the partial a failed attempt already showed the
/// reader goes into the transcript.
pub fn persist_partial_attempt_to_history(
    engine: &QueryEngine,
    result: &StreamAttemptResult,
) -> Result<(), TurnError> {
    let mut blocks = Vec::new();
    if !result.text_buffer.is_empty() {
        blocks.extend(split_answer_text_blocks(
            &result.text_buffer,
            result.narration_prefix_chars,
        )?);
    }
    // `query.py:3349-3356`: every completed call of the attempt, its
    // arguments as `json.dumps(tc.arguments, ensure_ascii=False)`.
    for tc in &result.tool_calls {
        blocks.push(ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: tc.id.clone(),
            name: tc.name.clone(),
            arguments_json: dumps_serde(
                &Value::Object(tc.arguments.clone()),
                DumpOptions::default().utf8(),
            ),
        }));
    }
    if blocks.is_empty() && result.reasoning_buffer.is_empty() {
        return Ok(());
    }
    let mut partial = Message::new(MessageRole::Assistant, blocks);
    partial.reasoning_content =
        (!result.reasoning_buffer.is_empty()).then(|| result.reasoning_buffer.clone());
    partial.metadata.insert(
        PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY.into(),
        serde_json::Value::Bool(true),
    );
    engine.with_state_host(|s| s.history.push(partial));
    Ok(())
}

/// The `record_partial_attempt` the loop offers a coordinate
/// (`partial(_persist_partial_attempt_to_history, engine, stream_result)`,
/// `query.py:3859`, `:3961`). A refused write is the callback's error: the
/// `TurnError` travels inside the `PortError` (`From<TurnError> for
/// PortError` carries it) and leaves the policy at the call, as the
/// reference's exception does; whatever the policy then does with it -
/// raise it on, which ends the turn with the refusal itself, or go on - is
/// the policy's.
pub fn partial_recorder(engine: &QueryEngine, result: &StreamAttemptResult) -> TurnCallback {
    partial_recorder_with(engine, result, persist_partial_attempt_to_history)
}

/// [`partial_recorder`] over the write `persist` (a test's refusal: the
/// crate's own write refuses nothing the reference accepts).
#[doc(hidden)]
pub fn partial_recorder_with(
    engine: &QueryEngine,
    result: &StreamAttemptResult,
    persist: fn(&QueryEngine, &StreamAttemptResult) -> Result<(), TurnError>,
) -> TurnCallback {
    let (engine, result) = (engine.clone(), result.clone());
    Arc::new(move || persist(&engine, &result).map_err(PortError::from))
}

/// `_rebuild_context_for_recovery(engine)` (`query.py:6434`): the context a
/// restart that asked for one streams from - the tool surface, the history
/// the model sees and the run's catalogue blocks, built as the context of
/// the next message is.
pub async fn rebuild_context_for_recovery(
    engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<RoundContext, TurnError> {
    RoundContext::next(engine, cx).await
}

/// `_reason_permits_provider_advance(exc)` (`query.py:3250`): a rate limit
/// or a timeout is its own answer; anything else advances only on a
/// verdict whose reason is one of `PROVIDER_ADVANCE_REASONS`, compared by
/// value.
pub fn reason_permits_provider_advance(exc: &PortError) -> bool {
    use crate::contracts::llm::{LlmErrorKind, PROVIDER_ADVANCE_REASONS};
    let Some(error) = crate::runtime::loop_strategies::llm_error_of(exc) else {
        return false;
    };
    if matches!(error.kind, LlmErrorKind::RateLimit | LlmErrorKind::Timeout) {
        return true;
    }
    let reason = match (&error.classified, &error.classified_fields) {
        (Some(verdict), _) => Some(verdict.reason.as_str().to_string()),
        // `str(getattr(reason, "value", reason))`.
        (None, Some(fields)) => fields.reason.as_ref().map(|reason| match reason {
            Value::String(text) => text.clone(),
            Value::Bool(true) => "True".into(),
            Value::Bool(false) => "False".into(),
            other => crate::json_utils::marker::text(other),
        }),
        (None, None) => None,
    };
    reason.is_some_and(|r| PROVIDER_ADVANCE_REASONS.iter().any(|a| a.as_str() == r))
}

/// `_advance_provider_chain(engine, exc, kind=...)` (`query.py:3271`) as
/// `advance_chain`: the whole provider moves to the chain's next rung, or
/// `""` when there is no chain, the failure does not advance, the advance
/// budget or the recovery budget is spent, or no rung is left.
pub fn advance_provider_chain(engine: &QueryEngine) -> ChainAdvance {
    let engine = engine.clone();
    Arc::new(move |cx, _, exc, kind| {
        let engine = engine.clone();
        let kind = kind.to_string();
        crate::ports::native(async move {
            let Some(chain) = cx.ports().provider_chain.clone() else {
                return Ok(String::new());
            };
            if !reason_permits_provider_advance(exc) {
                return Ok(String::new());
            }
            if engine.with_state_host(|s| s.provider_chain_advances)
                >= engine.rc().llm_provider_chain_max_advances
            {
                return Ok(String::new());
            }
            // Checked before the step and drawn after it.
            if !engine.recovery_budget_permits(Some(cx))? {
                return Ok(String::new());
            }
            if !chain.advance(cx, &kind).await? {
                return Ok(String::new());
            }
            draw(&engine, Some(cx), RecoveryKind::ChainAdvance)?;
            engine.with_state_host(|s| s.provider_chain_advances += 1);
            let llm = chain.current(cx)?;
            let name = chain.current_model_name(cx)?;
            engine.replace_llm(llm, Some(&name));
            let baseline = engine.with_state_host(|s| s.token_estimate_calibration_baseline);
            engine.set_token_estimate_calibration(baseline, &name);
            Ok(name)
        })
    })
}

/// `_handle_context_window_exceeded` (`query.py:5956`) as `context_overflow`.
pub fn handle_context_window_exceeded(engine: &QueryEngine) -> ContextOverflowRecovery {
    let engine = engine.clone();
    Arc::new(move |cx, _, exc, out| {
        let engine = engine.clone();
        Box::pin(async move {
            super::compaction_round::handle_context_window_exceeded(&engine, cx, exc, out).await
        })
    })
}

/// A `state_changed` that reports no transition, with `payload` after the
/// two states.
fn same_state_event(engine: &QueryEngine, payload: Vec<(&str, Value)>) -> TurnEvent {
    let state = Value::from(engine.state().as_str());
    let mut map = Map::new();
    map.insert("from".into(), state.clone());
    map.insert("to".into(), state);
    for (key, value) in payload {
        map.insert(key.into(), value);
    }
    TurnEvent::new(EventType::StateChanged, engine.config().run_id.clone(), map)
}

/// `_policy_fallback_event(engine, advanced_to, exc, error_class)`
/// (`query.py:566`): the run moved to another provider, and why.
pub fn fallback_event(
    engine: &QueryEngine,
    advanced_to: &str,
    exc: &PortError,
    error_class: Option<&str>,
) -> TurnEvent {
    let mut payload = vec![
        ("reason", Value::from("model_fallback_triggered")),
        ("fallback_model_id", Value::from(advanced_to)),
        ("primary_error", Value::from(exc.raised().message())),
    ];
    if let Some(class) = error_class {
        payload.push(("error_class", Value::from(class)));
    }
    same_state_event(engine, payload)
}

/// [`fallback_event`] as the provider-failure policy's announcer.
pub fn policy_fallback_event(engine: &QueryEngine) -> FallbackAnnouncer {
    let engine = engine.clone();
    Arc::new(move |_, _, advanced_to, exc, error_class| {
        Ok(fallback_event(&engine, advanced_to, exc, error_class))
    })
}

/// `_model_changed_event(engine, from_model, to_model, *, reason, exc,
/// error_class)` (`query.py:590`): the model that answers from here on,
/// the one it replaces, why, and the provider's verdict on the error when
/// it carried one.
pub fn model_change_event(
    engine: &QueryEngine,
    from_model: &str,
    to_model: &str,
    reason: &str,
    exc: Option<&PortError>,
    error_class: Option<&str>,
) -> TurnEvent {
    let failure = exc
        .and_then(crate::runtime::loop_strategies::llm_error_of)
        .as_ref()
        .and_then(crate::contracts::llm::provider_failure_of)
        .map_or(Value::Null, |f| {
            serde_json::to_value(f).unwrap_or(Value::Null)
        });
    let mut payload = Map::new();
    payload.insert("from".into(), Value::from(from_model));
    payload.insert("to".into(), Value::from(to_model));
    payload.insert("reason".into(), Value::from(reason));
    payload.insert(
        "error_class".into(),
        error_class.map_or(Value::Null, Value::from),
    );
    payload.insert("failure".into(), failure);
    TurnEvent::new(
        EventType::ModelChanged,
        engine.config().run_id.clone(),
        payload,
    )
}

/// [`model_change_event`] as the provider-failure policy's announcer.
pub fn model_changed_event(engine: &QueryEngine) -> ModelChangeAnnouncer {
    let engine = engine.clone();
    Arc::new(move |_, _, change: ModelChange<'_>| {
        Ok(model_change_event(
            &engine,
            change.left,
            change.advanced_to,
            change.reason,
            Some(change.exc),
            Some(change.error_class),
        ))
    })
}

/// `_current_chain_rung(engine)` (`query.py:622`): the rung the run is on,
/// named as the chain names it, or the configured model without a chain.
pub fn current_chain_rung(engine: &QueryEngine) -> CurrentRung {
    let engine = engine.clone();
    Arc::new(move |cx, _| match cx.ports().provider_chain.clone() {
        Some(chain) => chain.current_model_name(cx),
        None => Ok(engine.config().model_name.clone()),
    })
}

/// `_policy_transient_retry_event(engine, kind, attempt, backoff_seconds,
/// exc)` (`query.py:633`): the warning for whoever reads the logs, the event
/// for the host.
pub fn transient_retry_event(
    engine: &QueryEngine,
    kind: &str,
    attempt: i64,
    backoff_seconds: f64,
    exc: &PortError,
) -> TurnEvent {
    let config = engine.config();
    let message = exc.raised().message().to_string();
    tracing::warn!(
        target: LOGGER,
        "DIAG query.transient_llm_error_retry run={} tenant={} error_class={} attempt={}/{} backoff_seconds={:.3} message={}",
        config.run_id,
        config.tenant_id,
        kind,
        attempt,
        engine.rc().llm_transient_error_retry_max_attempts,
        backoff_seconds,
        message
    );
    same_state_event(
        engine,
        vec![
            ("reason", Value::from("transient_llm_error_retry")),
            ("error_class", Value::from(kind)),
            ("attempt", Value::from(attempt)),
            ("backoff_seconds", Value::from(backoff_seconds)),
            ("primary_error", Value::from(message)),
        ],
    )
}

/// [`transient_retry_event`] as the provider-failure policy's announcer.
pub fn policy_transient_retry_event(engine: &QueryEngine) -> RetryAnnouncer {
    let engine = engine.clone();
    Arc::new(move |_, _, kind, attempt, backoff_seconds, exc| {
        Ok(transient_retry_event(
            &engine,
            kind,
            attempt,
            backoff_seconds,
            exc,
        ))
    })
}

/// `_terminal_deadline_reached(engine)` (`query.py:8007`): the run's
/// wall-clock budget is at its finalisation threshold.
pub fn terminal_deadline_reached(engine: &QueryEngine) -> bool {
    let rc = engine.rc();
    let budget = rc.agent_max_seconds;
    if budget <= 0.0 {
        return false;
    }
    let started = engine.with_state_host(|s| s.run_started_monotonic);
    if started == 0.0 {
        return false;
    }
    let threshold = (budget - rc.agent_deadline_finalize_slack_seconds).max(0.0);
    engine.clock().monotonic() - started >= threshold
}

/// `_transient_retry_permitted(engine)` (`query.py:8550`): no stop was
/// asked for and the wall-clock budget is not at its threshold.
pub fn transient_retry_permitted_now(engine: &QueryEngine) -> bool {
    !engine.stop_requested() && !terminal_deadline_reached(engine)
}

/// [`transient_retry_permitted_now`] as `may_retry`.
pub fn transient_retry_permitted(engine: &QueryEngine) -> RunPredicate {
    let engine = engine.clone();
    Arc::new(move |_, _| Ok(transient_retry_permitted_now(&engine)))
}

/// `await _await_transient_retry_backoff(engine, seconds)` (`query.py:8563`):
/// the pause waits on the stop flag, not on the clock, and is clamped to
/// what is left of the run's wall-clock budget.
pub async fn transient_retry_backoff_wait(engine: &QueryEngine, seconds: f64) {
    let mut seconds = seconds;
    if seconds.is_nan() || seconds <= 0.0 {
        return;
    }
    let budget = engine.rc().agent_max_seconds;
    let started = engine.with_state_host(|s| s.run_started_monotonic);
    if budget > 0.0 && started != 0.0 {
        let left = budget - (engine.clock().monotonic() - started);
        seconds = seconds.min(left);
        if seconds.is_nan() || seconds <= 0.0 {
            return;
        }
    }
    let stopped = engine.stop_flag().wait();
    futures::pin_mut!(stopped);
    // A pause too long for a deadline (`wait_for(timeout=inf)`) ends on the
    // stop alone.
    let timer = engine.timer();
    let deadline = std::time::Duration::try_from_secs_f64(seconds)
        .ok()
        .and_then(|pause| timer.now().checked_add(pause));
    match deadline {
        Some(deadline) => {
            futures::future::select(timer.sleep_until(deadline), stopped).await;
        }
        None => stopped.await,
    }
}

/// [`transient_retry_backoff_wait`] as the policy's `BackoffWait`.
pub fn await_transient_retry_backoff(engine: &QueryEngine) -> BackoffWait {
    let engine = engine.clone();
    Arc::new(move |_, _, seconds| {
        let engine = engine.clone();
        crate::ports::native(async move {
            transient_retry_backoff_wait(&engine, seconds).await;
            Ok(())
        })
    })
}

/// The delay of [`transient_retry_backoff_seconds`] from its inputs:
/// `base * 2 ** (attempt - 1)` (none for a base that is not above zero),
/// a server-stated `retry_after` above zero taking precedence when longer,
/// both clamped by a ceiling above zero, never below zero. Python's
/// `max`/`min` keep the first of a pair they cannot order.
pub fn transient_retry_backoff(
    base: f64,
    ceiling: f64,
    attempt: i64,
    retry_after: Option<f64>,
) -> f64 {
    let exponent = (attempt - 1).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let mut delay = if base > 0.0 {
        base * 2f64.powi(exponent)
    } else {
        0.0
    };
    if let Some(after) = retry_after
        && after > 0.0
        && after > delay
    {
        delay = after;
    }
    if ceiling > 0.0 && ceiling < delay {
        delay = ceiling;
    }
    if delay > 0.0 { delay } else { 0.0 }
}

/// `_transient_retry_backoff_seconds(rc, attempt, exc)` (`query.py:8588`):
/// the `Retry-After` is the one the classifier put on the error's verdict.
pub fn transient_retry_backoff_seconds(
    rc: &crate::contracts::runtime_constants::LoopConstants,
    attempt: i64,
    exc: &PortError,
) -> f64 {
    let retry_after = crate::runtime::loop_strategies::llm_error_of(exc)
        .and_then(|e| e.classified)
        .and_then(|verdict| verdict.retry_after_seconds);
    transient_retry_backoff(
        rc.llm_transient_error_retry_backoff_base_seconds,
        rc.llm_transient_error_retry_backoff_max_seconds,
        attempt,
        retry_after,
    )
}

/// `_draw_transient_retry(engine)` (`query.py:618`): one in-place retry
/// drawn from the run's recovery budget.
pub fn draw_transient_retry(engine: &QueryEngine) -> RunPredicate {
    let engine = engine.clone();
    Arc::new(move |cx, _| draw(&engine, Some(cx), RecoveryKind::TransientRetry))
}

/// `engine.recovery_budget.draw(kind)`, for the turn's other recoveries.
/// A budget the host holds is reached through `cx`, on the loop's thread.
/// What the host's budget raises leaves the turn, as the method's exception
/// does in the reference.
pub(super) fn draw_recovery(
    engine: &QueryEngine,
    cx: &CallCx,
    kind: RecoveryKind,
) -> Result<bool, PortError> {
    draw(engine, Some(cx), kind)
}

/// `engine.recovery_budget.draw(kind)`.
fn draw(engine: &QueryEngine, cx: Option<&CallCx>, kind: RecoveryKind) -> Result<bool, PortError> {
    engine.draw_recovery_budget(cx, kind)
}

/// `_charge_empty_round` (`query.py:513`): the counter, and a draw on the
/// recovery budget; a refused draw reports the round as past the bound.
pub fn charge_empty_round(engine: &QueryEngine) -> crate::runtime::turn_policies::RunFn<i64> {
    let engine = engine.clone();
    Arc::new(move |cx, _| {
        let spent = engine.with_state_host(|s| {
            s.consecutive_empty_responses += 1;
            s.consecutive_empty_responses
        });
        if !draw(&engine, Some(cx), RecoveryKind::EmptyResponse)? {
            return Ok(spent.max(engine.rc().max_consecutive_empty_responses + 1));
        }
        Ok(spent)
    })
}

/// A user message of recovery scaffolding, marked with `kind`.
fn recovery_prompt(text: &str, kind: &str) -> Message {
    let mut message = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(text))],
    );
    message
        .metadata
        .insert(SYNTHETIC_RECOVERY_METADATA_KEY.into(), Value::from(kind));
    message
}

/// `_append_thinking_continue_prompt` (`query.py:388`).
pub fn append_thinking_continue_prompt(engine: &QueryEngine) -> HistoryAppender {
    let engine = engine.clone();
    Arc::new(move |_, _| {
        let message = recovery_prompt(
            &engine.rc().continue_prompt_text,
            SYNTHETIC_RECOVERY_THINKING_CONTINUE,
        );
        engine.with_state_host(|s| s.history.push(message));
        Ok(())
    })
}

/// `_policy_continue_prompt_event(engine, round_, reasoning_chars)`
/// (`query.py:492`): a continue prompt went in, and what the round produced
/// instead.
pub fn continue_prompt_event(engine: &QueryEngine, round: i64, reasoning_chars: i64) -> TurnEvent {
    same_state_event(
        engine,
        vec![
            ("reason", Value::from("continue_prompt_injected")),
            ("round", Value::from(round)),
            ("reasoning_content_chars", Value::from(reasoning_chars)),
        ],
    )
}

/// [`continue_prompt_event`] as the empty-turn policy's primitive.
pub fn policy_continue_prompt_event(engine: &QueryEngine) -> ContinuePromptEvent {
    let engine = engine.clone();
    Arc::new(move |_, _, round, reasoning_chars| {
        Ok(continue_prompt_event(&engine, round, reasoning_chars))
    })
}

/// The temporary reasoning controls a reasoning-only length cut sets
/// (`_reasoning_recovery_thinking_enabled`, `_reasoning_recovery_effort`,
/// `query_engine.py:1561-1562`): they come before the live and configured
/// controls while set. Not in `_REARM_PRESERVED_ATTRS`, so they live in the
/// engine's slots and a re-arm clears them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReasoningRecovery {
    /// `_reasoning_recovery_thinking_enabled`.
    pub thinking_enabled: Option<bool>,
    /// `_reasoning_recovery_effort`.
    pub effort: Option<String>,
}

/// The overrides as they are now.
pub fn reasoning_recovery(engine: &QueryEngine) -> ReasoningRecovery {
    engine
        .slots()
        .with_unwitnessed(|s: &mut ReasoningRecovery| s.clone())
}

/// Set the overrides (a snapshot's restore, a host's assignment).
pub fn set_reasoning_recovery(engine: &QueryEngine, value: ReasoningRecovery) {
    engine
        .slots()
        .with_unwitnessed(|s: &mut ReasoningRecovery| *s = value);
}

/// `clear_reasoning_recovery_overrides()` (`query_engine.py:4348`): drop the
/// temporary controls without refunding the retry budget.
pub fn clear_reasoning_recovery_overrides(engine: &QueryEngine) {
    set_reasoning_recovery(engine, ReasoningRecovery::default());
}

/// `reset_reasoning_recovery()` (`query_engine.py:4353`): clear the
/// temporary controls and start a fresh retry budget.
pub fn reset_reasoning_recovery(engine: &QueryEngine) {
    clear_reasoning_recovery_overrides(engine);
    engine.with_state_host(|s| s.reasoning_length_cut_count = 0);
}

/// The effort the first step lowers to (`query.py:406-408`).
const LOWERED_EFFORT: &str = "low";

/// What a reasoning-only cut changes before the round is asked again
/// (`_REASONING_CUT_EFFORT_LOW`, `_REASONING_CUT_THINKING_OFF`).
const REASONING_CUT_EFFORT_LOW: &str = "reasoning_effort=low";
const REASONING_CUT_THINKING_OFF: &str = "thinking=off";

/// `_reasoning_cut_change(engine, round_)`: the control change a
/// reasoning-only cut in round `round` makes, or `None`. Reads only;
/// [`step_reasoning`] applies it, and the stream watch asks it whether a cut it
/// made would be retried at all.
pub fn reasoning_cut_change(engine: &QueryEngine, round: i64) -> Option<&'static str> {
    /// The run mode whose thinking a cut never disables (`query.py:412`).
    const DEEP_RUN_MODE: &str = "deep";
    if round == 1 && engine.effective_reasoning_effort() != LOWERED_EFFORT {
        return Some(REASONING_CUT_EFFORT_LOW);
    }
    if engine.rc().reasoning_length_cut_disable_thinking
        && engine.config().run_mode != DEEP_RUN_MODE
        && engine.effective_thinking_enabled()
    {
        return Some(REASONING_CUT_THINKING_OFF);
    }
    None
}

/// `_step_reasoning_after_cut(engine, round_)` (`query.py:405-417`): the
/// next bounded control change after a reasoning-only cut, `None` when no
/// step is left.
pub fn step_reasoning_after_cut(engine: &QueryEngine) -> ReasoningCutStep {
    let engine = engine.clone();
    Arc::new(move |_, _, round| Ok(step_reasoning(&engine, round)))
}

/// The step of [`step_reasoning_after_cut`] itself: the change made, as
/// the policy reports it, or `None`.
pub fn step_reasoning(engine: &QueryEngine, round: i64) -> Option<String> {
    let change = reasoning_cut_change(engine, round);
    match change {
        Some(REASONING_CUT_EFFORT_LOW) => {
            engine
                .slots()
                .with_unwitnessed(|s: &mut ReasoningRecovery| {
                    s.effort = Some(LOWERED_EFFORT.to_string());
                });
        }
        Some(REASONING_CUT_THINKING_OFF) => {
            engine
                .slots()
                .with_unwitnessed(|s: &mut ReasoningRecovery| s.thinking_enabled = Some(false));
        }
        _ => {}
    }
    change.map(str::to_owned)
}

/// `_restore_reasoning_after_cut(engine)` (`query.py:420`).
pub fn restore_reasoning_after_cut(
    engine: &QueryEngine,
) -> crate::runtime::turn_policies::empty_model_turn::ReasoningCutRestore {
    let engine = engine.clone();
    Arc::new(move |_, _| {
        restore_reasoning_controls(&engine);
        Ok(())
    })
}

/// `_append_reasoning_cut_nudge` (`query.py:425`).
pub fn append_reasoning_cut_nudge(engine: &QueryEngine) -> HistoryAppender {
    let engine = engine.clone();
    Arc::new(move |_, _| {
        let message = recovery_prompt(
            &engine.rc().reasoning_length_cut_nudge_text,
            SYNTHETIC_RECOVERY_REASONING_CUT,
        );
        engine.with_state_host(|s| s.history.push(message));
        Ok(())
    })
}

/// `_policy_reasoning_cut_event(engine, round_, control_change,
/// reasoning_chars, stream_cut_reason)` (`query.py:439`).
pub fn reasoning_cut_event(
    engine: &QueryEngine,
    round: i64,
    control_change: &str,
    reasoning_chars: i64,
    stream_cut_reason: Option<&str>,
) -> TurnEvent {
    tracing::warn!(
        target: LOGGER,
        "reasoning-only length cut: {} chars of reasoning and no answer; retry {} with {}",
        reasoning_chars,
        round,
        control_change
    );
    let mut fields = vec![
        ("reason", Value::from("reasoning_length_cut_retry")),
        ("round", Value::from(round)),
        ("changed", Value::from(control_change)),
        ("reasoning_content_chars", Value::from(reasoning_chars)),
    ];
    if let Some(reason) = stream_cut_reason {
        // The run cut the round short of the output cap, not the server.
        fields.push(("stream_cut_reason", Value::from(reason)));
    }
    same_state_event(engine, fields)
}

/// [`reasoning_cut_event`] as the empty-turn policy's primitive.
pub fn policy_reasoning_cut_event(engine: &QueryEngine) -> ReasoningCutEvent {
    let engine = engine.clone();
    Arc::new(
        move |_, _, round, control_change, reasoning_chars, stream_cut_reason| {
            Ok(reasoning_cut_event(
                &engine,
                round,
                control_change,
                reasoning_chars,
                stream_cut_reason,
            ))
        },
    )
}

/// `OutputCapRecoveryPolicy(...)` of `_CORE_TURN_POLICIES`
/// (`query.py:13813`): a round the output budget cut short. A round cut
/// mid-prose is resumed (`RESUME_PROMPT`) on the run's
/// `_max_output_recovery_count`; past the bound it winds down or ends on
/// `output_length_exhausted`. A round cut mid-call salvages, dispatches and
/// parks through the dispatch area's primitives.
pub fn output_cap_policy(
    engine: &QueryEngine,
) -> crate::runtime::turn_policies::output_cap::OutputCapRecoveryPolicy {
    use crate::runtime::turn_policies::output_cap::{OutputCapArgs, OutputCapRecoveryPolicy};
    let siblings = super::dispatch::sibling_primitives(engine);
    let (e4, e5, e6) = (engine.clone(), engine.clone(), engine.clone());
    let (ad, wd, hm, rm, re) = (
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
        engine.clone(),
    );
    OutputCapRecoveryPolicy::new(OutputCapArgs {
        // `_output_recoveries_spent` / `_charge_output_recovery` /
        // `_reset_output_recoveries` (`query.py:706-716`).
        recoveries: RunCount::OutputRecoveries.counter(engine),
        salvage: super::terminal::truncation_salvage(engine),
        // The round's own primitives (`query.py:13813-13831`): the
        // finished siblings of a cut message run through `_dispatch_tool`.
        dispatch: siblings.dispatch,
        // The admission of a message's calls, which every sibling a recovery
        // dispatches is held to (`_CORE_TURN_POLICIES`).
        admit: Arc::new(move |_, _, calls| {
            Ok(super::dispatch::admit_tool_calls(&ad, calls, false))
        }),
        wound_down: Arc::new(move |_, _, calls| {
            Ok(super::dispatch::wind_down_refuses_every_call(&wd, calls))
        }),
        hold_message_calls: Arc::new(move |_, _| {
            super::dispatch::hold_message_calls(&hm);
            Ok(())
        }),
        release_message_calls: Arc::new(move |_, _| {
            super::dispatch::release_message_calls(&rm);
            Ok(())
        }),
        park: siblings.park,
        parked_event: siblings.parked_event,
        result_is_terminal: siblings.result_is_terminal,
        pair_orphans: siblings.pair_orphans,
        // `_policy_truncation_result_event` (`query.py:766`).
        recovery_result_event: Arc::new(move |_, _, call_id, message| {
            Ok(super::policy_truncation_result_event(&re, call_id, message))
        }),
        wind_down: super::terminal::enter_soft_stop(engine),
        wind_down_budget: super::terminal::soft_stop_turn_budget(engine),
        // `_pin_terminal_backstop` (`query.py:719`).
        pin_backstop: Arc::new(move |_, _| {
            pin_terminal_backstop(&e4);
            Ok(())
        }),
        llm_terminal: Arc::new(move |_, _, exc, kind, out| {
            let engine = e5.clone();
            Box::pin(async move { super::emit_llm_terminal(&engine, exc, kind, out).await })
        }),
        // `_policy_state_payload_event` (`query.py:729`).
        state_event: Arc::new(move |_, _, payload| {
            Ok(super::policy_state_payload_event(&e6, payload))
        }),
        forcing_request_open: {
            let engine = engine.clone();
            Arc::new(move |_, _| {
                Ok(crate::runtime::forced_terminal::request_mode(&engine).is_some())
            })
        },
    })
}

/// One of the run's recovery counters the turn's policies read, charge and
/// reset (`query.py:529-817`, `:1277-1287`): each a field of the engine's
/// state, the same field the engine's private attribute of that name is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunCount {
    /// `_consecutive_empty_responses` (`_reset_empty_rounds`, `:529`).
    EmptyRounds,
    /// `_reasoning_length_cut_count` (`_reasoning_cut_rounds_spent`, `:533`).
    ReasoningCutRounds,
    /// `_max_output_recovery_count` (`_output_recoveries_spent`, `:706`).
    OutputRecoveries,
    /// `_transient_stream_retry_count` (`_transient_retries_spent`, `:740`).
    TransientRetries,
    /// `_tool_call_truncated_recovery_count` (`_truncation_recoveries_spent`,
    /// `:753`).
    TruncationRecoveries,
    /// `_post_tool_empty_nudge_count` (`_post_tool_nudges_spent`, `:807`).
    PostToolNudges,
    /// `_loop_guard_nudge_count` (`_loop_guard_nudges_spent`, `:1277`).
    LoopGuardNudges,
}

impl RunCount {
    fn field(self, s: &mut crate::runtime::query_engine::EngineState) -> &mut i64 {
        match self {
            Self::EmptyRounds => &mut s.consecutive_empty_responses,
            Self::ReasoningCutRounds => &mut s.reasoning_length_cut_count,
            Self::OutputRecoveries => &mut s.max_output_recovery_count,
            Self::TransientRetries => &mut s.per_turn.transient_stream_retry_count,
            Self::TruncationRecoveries => &mut s.per_turn.tool_call_truncated_recovery_count,
            Self::PostToolNudges => &mut s.per_turn.post_tool_empty_nudge_count,
            Self::LoopGuardNudges => &mut s.loop_guard_nudge_count,
        }
    }

    /// How much of the count is spent.
    pub fn spent(self, engine: &QueryEngine) -> i64 {
        engine.with_state_host(|s| *self.field(s))
    }

    /// Spend one; the new count.
    pub fn charge(self, engine: &QueryEngine) -> i64 {
        engine.with_state_host(|s| {
            let field = self.field(s);
            *field += 1;
            *field
        })
    }

    /// Give the whole count back.
    pub fn reset(self, engine: &QueryEngine) {
        engine.with_state_host(|s| *self.field(s) = 0);
    }

    /// The count as a policy's [`RunCounter`](crate::runtime::turn_policies::RunCounter).
    pub fn counter(self, engine: &QueryEngine) -> crate::runtime::turn_policies::RunCounter {
        let (e1, e2, e3) = (engine.clone(), engine.clone(), engine.clone());
        crate::runtime::turn_policies::RunCounter {
            read: Arc::new(move |_, _| Ok(self.spent(&e1))),
            charge: Arc::new(move |_, _| Ok(self.charge(&e2))),
            reset: Arc::new(move |_, _| {
                self.reset(&e3);
                Ok(())
            }),
        }
    }
}

/// `_pin_terminal_backstop(engine)` (`query.py:719`): the wind-down turns
/// are the run's last, recovery-free ones.
pub fn pin_terminal_backstop(engine: &QueryEngine) {
    engine.with_state_host(|s| s.terminal_backstop_turn_active = true);
}

/// `_restore_reasoning_after_cut(engine)` (`query.py:420`): the
/// operator-selected controls back after a length-cut recovery.
pub fn restore_reasoning_controls(engine: &QueryEngine) {
    clear_reasoning_recovery_overrides(engine);
}
