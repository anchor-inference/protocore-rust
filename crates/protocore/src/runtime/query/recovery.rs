// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: what the turn does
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
use crate::contracts::types::{Message, MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::runtime::query_engine::{QueryEngine, TurnError, unbuilt_port_error};
use crate::runtime::turn_policies::PolicyStop;
use crate::runtime::turn_policies::empty_model_turn::{
    ContinuePromptEvent, ReasoningCutEvent, ReasoningCutStep,
};
use crate::runtime::turn_policies::provider_failure::{
    BackoffWait, ChainAdvance, ContextOverflowRecovery, FallbackAnnouncer, RetryAnnouncer,
};
use crate::runtime::turn_policies::{HistoryAppender, RunPredicate};

const AREA: &str = "stream";

fn not_built(what: &str) -> PortError {
    unbuilt_port_error(AREA, what)
}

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
    if !result.tool_calls.is_empty() {
        return Err(TurnError::unbuilt(
            AREA,
            "_persist_partial_attempt_to_history with completed tool calls",
        ));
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

/// `_rebuild_context_for_recovery(engine)` (`query.py:6434`): the context a
/// restart that asked for one streams from.
pub async fn rebuild_context_for_recovery(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
) -> Result<RoundContext, TurnError> {
    Err(TurnError::unbuilt(AREA, "_rebuild_context_for_recovery"))
}

/// The `output_truncated` coordinate (`query.py:3851`) while the core's
/// `OutputCapRecoveryPolicy` is not in the set the loop is driven by: a
/// round without a finish is a cut one, which that policy resumes unless
/// the run was stopped (`turn_policies/output_cap.py:180-200`). Refused
/// rather than let through as a finished round.
pub fn output_truncated_without_policy(
    engine: &QueryEngine,
    result: &StreamAttemptResult,
) -> Result<(), TurnError> {
    if result.finish_reason.is_none() && !engine.stop_requested() {
        return Err(TurnError::unbuilt(
            AREA,
            "OutputCapRecoveryPolicy over a round that ended without a finish",
        ));
    }
    Ok(())
}

/// `_advance_provider_chain` (`query.py:3271`) as `advance_chain`: `""`
/// with no chain configured.
pub fn advance_provider_chain(_engine: &QueryEngine) -> ChainAdvance {
    Arc::new(|cx, _, _, _| {
        let chained = cx.ports().provider_chain.is_some();
        crate::ports::ready(if chained {
            Err(not_built("_advance_provider_chain with a provider chain"))
        } else {
            Ok(String::new())
        })
    })
}

/// `_handle_context_window_exceeded` (`query.py:5956`) as `context_overflow`.
pub fn handle_context_window_exceeded(_engine: &QueryEngine) -> ContextOverflowRecovery {
    Arc::new(|_, _, _, _| {
        Box::pin(async {
            Err(PolicyStop::Port(not_built(
                "_handle_context_window_exceeded",
            )))
        })
    })
}

/// `_policy_fallback_event` (`query.py:566`).
pub fn policy_fallback_event(_engine: &QueryEngine) -> FallbackAnnouncer {
    Arc::new(|_, _, _, _, _| Err(not_built("_policy_fallback_event")))
}

/// `_policy_transient_retry_event` (`query.py:633`).
pub fn policy_transient_retry_event(_engine: &QueryEngine) -> RetryAnnouncer {
    Arc::new(|_, _, _, _, _, _| Err(not_built("_policy_transient_retry_event")))
}

/// `_transient_retry_permitted` (`query.py:8550`) as `may_retry`.
pub fn transient_retry_permitted(_engine: &QueryEngine) -> RunPredicate {
    Arc::new(|_, _| Err(not_built("_transient_retry_permitted")))
}

/// `_await_transient_retry_backoff` (`query.py:8563`).
pub fn await_transient_retry_backoff(_engine: &QueryEngine) -> BackoffWait {
    Arc::new(|_, _, _| crate::ports::ready(Err(not_built("_await_transient_retry_backoff"))))
}

/// `_draw_transient_retry` (`query.py:618`).
pub fn draw_transient_retry(_engine: &QueryEngine) -> RunPredicate {
    Arc::new(|_, _| Err(not_built("_draw_transient_retry")))
}

/// `_charge_empty_round` (`query.py:513`): the counter, and a draw on the
/// recovery budget.
pub fn charge_empty_round(_engine: &QueryEngine) -> crate::runtime::turn_policies::RunFn<i64> {
    Arc::new(|_, _| Err(not_built("_charge_empty_round (recovery_budget.draw)")))
}

/// `_append_thinking_continue_prompt` (`query.py:388`).
pub fn append_thinking_continue_prompt(_engine: &QueryEngine) -> HistoryAppender {
    Arc::new(|_, _| Err(not_built("_append_thinking_continue_prompt")))
}

/// `_policy_continue_prompt_event` (`query.py:492`).
pub fn policy_continue_prompt_event(_engine: &QueryEngine) -> ContinuePromptEvent {
    Arc::new(|_, _, _, _| Err(not_built("_policy_continue_prompt_event")))
}

/// `_step_reasoning_after_cut` (`query.py:405`).
pub fn step_reasoning_after_cut(_engine: &QueryEngine) -> ReasoningCutStep {
    Arc::new(|_, _, _| Err(not_built("_step_reasoning_after_cut")))
}

/// `_append_reasoning_cut_nudge` (`query.py:425`).
pub fn append_reasoning_cut_nudge(_engine: &QueryEngine) -> HistoryAppender {
    Arc::new(|_, _| Err(not_built("_append_reasoning_cut_nudge")))
}

/// `_policy_reasoning_cut_event` (`query.py:439`).
pub fn policy_reasoning_cut_event(_engine: &QueryEngine) -> ReasoningCutEvent {
    Arc::new(|_, _, _, _, _| Err(not_built("_policy_reasoning_cut_event")))
}
