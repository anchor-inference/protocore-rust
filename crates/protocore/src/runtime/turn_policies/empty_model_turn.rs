// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/empty_model_turn.py @ bd26cea.
//!
//! A round that came back with nothing usable in it.
//!
//! Reasoning-only rounds cut by the output cap are retried without retaining
//! the incomplete reasoning: effort is lowered, then thinking is disabled when
//! the run mode permits it. A reasoning-only round the run itself stopped
//! reading short of the cap is retried the same way, without the note that
//! says the limit was reached. A reasoning-only round the model ended itself is
//! given the reasoning back plus a short prompt to continue. A round with
//! nothing at all, arriving straight after tool results, is a model treating
//! the tool result as the last word: it is handed an API-valid pair - an empty
//! assistant turn so the sequence never goes tool -> user, and a corrective
//! nudge - and re-run.
//!
//! All are bounded. Reasoning-only length cuts and model-ended reasoning use
//! separate counters, so one shape cannot spend the other's budget. Past the
//! bound the thinking traps wind the run down and, if they cannot, end it. The
//! post-tool nudge simply stops and lets the ordinary end-of-turn policies
//! decide.
//!
//! A round that produced anything at all clears the counters, so a single early
//! empty response does not permanently consume either budget.
//!
//! None of this applies while the run's terminal call is being forced after a
//! delivered answer. The round that came back empty there was a request for one
//! tool call, and every recovery above would put words in front of the model -
//! a "continue" under a finished answer reads as an invitation to write another
//! one. Such a round is the forcing's to retry, on its own budget, so it passes
//! through untouched.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::run_ceilings::{TerminalEmitter, WindDownBudget, WindDownEntry};
use super::soft_stop_causes as soft_stop;
use super::{
    EventSink, HistoryAppender, NativeTurnPolicy, PolicyResult, RunCounter, RunFn, RunPredicate,
    StateChangeEmitter, await_port, llm_port_error,
};
use crate::contracts::llm::{LlmError, LlmErrorKind};
use crate::contracts::turn_policy::{
    STREAM_CUT_REASONING_ONLY, TurnContext, TurnCoordinate, TurnDirective,
};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;

/// The event that says a continue prompt went in, with the round it was and
/// how much reasoning the model had produced instead of an answer
/// (`ContinuePromptEvent(engine, round, reasoning_chars)`).
pub type ContinuePromptEvent =
    Arc<dyn Fn(&CallCx, &dyn TurnState, i64, i64) -> Result<TurnEvent, PortError> + Send + Sync>;

/// Lower the reasoning control one step for the round, and say what changed
/// (`ReasoningCutStep(engine, round)`); `None` when nothing could be lowered.
pub type ReasoningCutStep =
    Arc<dyn Fn(&CallCx, &dyn TurnState, i64) -> Result<Option<String>, PortError> + Send + Sync>;

/// Put the reasoning controls back as the run had them
/// (`ReasoningCutRestore`).
pub type ReasoningCutRestore = RunFn<()>;

/// The event that says a reasoning-only cut is retried (`ReasoningCutEvent(engine,
/// round, control_change, reasoning_chars, stream_cut_reason)`): the round, the
/// control change, the reasoning produced, and why the run cut the round short
/// (`None` when the output cap did).
pub type ReasoningCutEvent = Arc<
    dyn Fn(&CallCx, &dyn TurnState, i64, &str, i64, Option<&str>) -> Result<TurnEvent, PortError>
        + Send
        + Sync,
>;

/// The callables [`EmptyModelTurnPolicy`] is built from, by their names in the
/// reference's constructor.
pub struct EmptyModelTurnArgs {
    /// Counts the empty rounds.
    pub empty_rounds: RunCounter,
    /// Counts the rounds cut short in their reasoning.
    pub reasoning_cut_rounds: RunCounter,
    /// Counts the nudges after a tool round.
    pub post_tool_nudges: RunCounter,
    /// Appends the continue prompt.
    pub append_continue_prompt: HistoryAppender,
    /// Appends the nudge after a tool round.
    pub append_post_tool_nudge: HistoryAppender,
    /// Emits the continue prompt's event.
    pub continue_prompt_event: ContinuePromptEvent,
    /// Takes the step after a cut reasoning (a larger budget, thinking off).
    pub reasoning_cut_step: ReasoningCutStep,
    /// Restores what that step changed.
    pub reasoning_cut_restore: ReasoningCutRestore,
    /// Appends the nudge of a cut reasoning.
    pub append_reasoning_cut_nudge: HistoryAppender,
    /// Emits the event of a cut reasoning.
    pub reasoning_cut_event: ReasoningCutEvent,
    /// Starts the wind-down.
    pub enter_wind_down: WindDownEntry,
    /// The wind-down's budget.
    pub wind_down_budget: WindDownBudget,
    /// Ends the run with a model failure.
    pub llm_terminal: TerminalEmitter,
    /// Emits the state change.
    pub state_change: StateChangeEmitter,
    /// Whether a terminal call is being forced.
    pub forcing_terminal_call: RunPredicate,
}

/// Recover a round that produced nothing the run can use.
pub struct EmptyModelTurnPolicy {
    args: EmptyModelTurnArgs,
}

impl EmptyModelTurnPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "empty_model_turn";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::EmptyModelTurn];

    /// The policy of `args`.
    pub fn new(args: EmptyModelTurnArgs) -> Self {
        Self { args }
    }

    fn directive(turn: &TurnContext) -> TurnDirective {
        turn.outcome.snapshot().directive
    }

    /// The model spent its output budget thinking and said nothing.
    async fn thinking_trap(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        bound: i64,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        let round = (args.empty_rounds.charge)(cx, engine)?;
        // Keep the reasoning the round did produce: the next request re-injects
        // it, and some providers require that it be there.
        turn.record_partial_attempt()?;
        if round <= bound {
            (args.append_continue_prompt)(cx, engine)?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::RestartTurn;
                outcome.rebuild_context = true;
                outcome.reason = "continue_prompt_injected".to_owned();
            });
            out.emit((args.continue_prompt_event)(
                cx,
                engine,
                round,
                turn.reasoning_chars,
            )?)
            .await?;
            return Ok(());
        }
        // Round after round of thinking and nothing consumable. Wind the run
        // down so it is asked for the best answer its evidence supports rather
        // than producing none at all. The count is deliberately not reset by the
        // per-message recovery reset, so another empty round during the
        // wind-down comes back here and falls through to the terminal below
        // under the original reason.
        self.nothing_consumable(
            cx,
            turn,
            "thinking_eats_all_tokens",
            "thinking_eats_all_tokens",
            "consecutive empty responses with reasoning_content exceeded rc.max_consecutive_empty_responses",
            out,
        )
        .await
    }

    /// Retry a reasoning-only length cut without retaining partial thought.
    async fn length_cut(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        let round = (args.reasoning_cut_rounds.charge)(cx, engine)?;
        if round <= engine.rc(cx)?.reasoning_length_cut_retries {
            let control_change = (args.reasoning_cut_step)(cx, engine, round)?;
            if let Some(control_change) = control_change {
                // The nudge tells the model it reached its output limit, which is
                // only true at the cap. A round the run cut short of it is
                // retried on the control change alone.
                if round == 1
                    && turn.stream_cut_reason.as_deref() != Some(STREAM_CUT_REASONING_ONLY)
                {
                    (args.append_reasoning_cut_nudge)(cx, engine)?;
                }
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::RestartTurn;
                    outcome.rebuild_context = true;
                    outcome.reason = "reasoning_length_cut_retry".to_owned();
                });
                out.emit((args.reasoning_cut_event)(
                    cx,
                    engine,
                    round,
                    &control_change,
                    turn.reasoning_chars,
                    turn.stream_cut_reason.as_deref(),
                )?)
                .await?;
                return Ok(());
            }
        }
        (args.reasoning_cut_restore)(cx, engine)?;
        self.nothing_consumable(
            cx,
            turn,
            "reasoning_length_cut",
            "reasoning_length_cut",
            "reasoning-only length-limited responses exhausted rc.reasoning_length_cut_retries",
            out,
        )
        .await
    }

    async fn nothing_consumable(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        reason: &str,
        kind: &str,
        detail: &str,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        // The endpoint answered every one of these rounds; what failed is the
        // model's output. The provider-error notice would tell the model the
        // endpoint was unreachable, and it would pass that on as the reason.
        let events = (args.enter_wind_down)(
            cx,
            engine,
            soft_stop::CAUSE_MODEL_NO_PROGRESS,
            Some(&format!("{kind}: {detail}")),
            None,
        )?;
        if !events.is_empty() {
            let idx = turn.flags.with(|flags| flags.assistant_message_idx);
            let budget = (args.wind_down_budget)(cx, engine, idx)?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::RestartTurn;
                outcome.turn_budget = Some(budget);
                outcome.rebuild_context = true;
                outcome.reason = soft_stop::CAUSE_MODEL_NO_PROGRESS.to_owned();
            });
            for event in events {
                out.emit(event).await?;
            }
            await_port(cx, engine.persist_snapshot(cx)).await?;
            return Ok(());
        }
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::EndTurn;
            outcome.reason = reason.to_owned();
        });
        let error = llm_port_error(LlmError::new(LlmErrorKind::Provider, detail, None, None));
        (args.llm_terminal)(cx, engine, &error, kind, out).await
    }
}

impl NativeTurnPolicy for EmptyModelTurnPolicy {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn coordinates(&self) -> &[TurnCoordinate] {
        &Self::COORDINATES
    }

    fn apply<'a>(
        &'a self,
        cx: &'a CallCx,
        turn: &'a TurnContext,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            let engine: &dyn TurnState = &*turn.engine;
            let args = &self.args;
            if (args.forcing_terminal_call)(cx, engine)? {
                return Ok(());
            }
            let rc = engine.rc(cx)?;
            let bound = rc.max_consecutive_empty_responses;
            let empty_of_everything =
                !turn.text_emitted && !turn.tool_calls_pending && !turn.reasoning_emitted;

            if turn.finish_reason == "length"
                && !turn.text_emitted
                && !turn.tool_calls_pending
                && turn.reasoning_emitted
            {
                self.length_cut(cx, turn, out).await?;
                if Self::directive(turn) != TurnDirective::Proceed {
                    return Ok(());
                }
            } else if !turn.text_emitted
                && !turn.tool_calls_pending
                && turn.reasoning_emitted
                && bound > 0
            {
                self.thinking_trap(cx, turn, bound, out).await?;
                if Self::directive(turn) != TurnDirective::Proceed {
                    return Ok(());
                }
            }

            // The trap either did not engage or was recovered from; either way
            // the count starts again, so a later turn that trips it gets a fresh
            // one.
            (args.empty_rounds.reset)(cx, engine)?;
            (args.reasoning_cut_rounds.reset)(cx, engine)?;
            (args.reasoning_cut_restore)(cx, engine)?;

            // If the nudge budget is spent the turn finishes through the ordinary
            // end-of-turn path, which has its own answer for a run with nothing
            // to show. The count is NOT given back, so this cannot be looped on.
            if rc.resilience_post_tool_empty_nudge_enabled
                && empty_of_everything
                && turn.tool_results_ready
                && bound > 0
                && (args.post_tool_nudges.charge)(cx, engine)? <= bound
            {
                (args.append_post_tool_nudge)(cx, engine)?;
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::RestartTurn;
                    outcome.rebuild_context = true;
                    outcome.reason = "post_tool_empty_nudge".to_owned();
                });
                out.emit((args.state_change)(cx, engine, "post_tool_empty_nudge")?)
                    .await?;
                return Ok(());
            }

            if !empty_of_everything {
                (args.post_tool_nudges.reset)(cx, engine)?;
            }
            Ok(())
        })
    }
}
