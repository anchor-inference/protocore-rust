// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/run_ceilings.py @ 0e80b0c.
//!
//! The bounds of a run, and the one wind-down they all lead to.
//!
//! Five things can tell a run it is out of room: the cumulative tool-call
//! budget, the cumulative output-token budget, a run-level precondition that
//! burnt its attempts, the cap on assistant messages in one turn, and the wall
//! clock. They used to end in five different places, each with its own idea of
//! what "stop now" meant, and only one of them actually stopped anything.
//!
//! Now they all start the same wind-down: the model is told, its tools are
//! taken away, and it gets a small budget of turns to write the answer it
//! already has the evidence for. What differs between them is only which bound
//! was reached, which is a fact the transcript carries.
//!
//! The two that cannot be wound down end the run instead. A precondition that
//! was asked for and never met must not be answered around. And a turn budget
//! spent for the SECOND time, with the wind-down already run, is exhaustion: it
//! routes to the failure terminal, so nothing downstream scores a
//! budget-exhausted run green.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::soft_stop_causes as soft_stop;
use super::{
    EventSink, EventSource, HistoryAppender, LlmTerminal, NativeTurnPolicy, PolicyResult,
    RunPredicate, await_port, llm_port_error,
};
use crate::contracts::llm::{LlmError, LlmErrorKind, ProviderFailure};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::contracts::types::StopReason;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::loop_state::LoopState;

/// Enter the wind-down for a named cause (`WindDownEntry(engine, cause=...,
/// detail=..., failure=...)`); empty when it is already running or switched
/// off, in which case the bound has to end the run itself. `detail` is given
/// by the empty-turn and provider-failure policies, `failure` (the adapter's
/// verdict) only by the latter.
pub type WindDownEntry = Arc<
    dyn Fn(
            &CallCx,
            &dyn TurnState,
            &str,
            Option<&str>,
            Option<&ProviderFailure>,
        ) -> Result<Vec<TurnEvent>, PortError>
        + Send
        + Sync,
>;

/// The turns the wind-down gets, counted from where the run actually is
/// (`WindDownBudget(engine, assistant_message_idx)`).
pub type WindDownBudget =
    Arc<dyn Fn(&CallCx, &dyn TurnState, i64) -> Result<i64, PortError> + Send + Sync>;

/// A terminal that is an upstream failure (`TerminalEmitter`).
pub type TerminalEmitter = LlmTerminal;

/// The end-of-turn frame, on a run already in its terminal state
/// (`MessageStopEmitter(engine, stop_reason)`).
pub type MessageStopEmitter =
    Arc<dyn Fn(&CallCx, &dyn TurnState, &str) -> Result<TurnEvent, PortError> + Send + Sync>;

/// A state-change event across a real transition (`TransitionEmitter(engine,
/// from_state, to_state, reason=...)`).
pub type TransitionEmitter = Arc<
    dyn Fn(&CallCx, &dyn TurnState, LoopState, LoopState, &str) -> Result<TurnEvent, PortError>
        + Send
        + Sync,
>;

/// Say, in the run's log, that the output-token budget is spent
/// (`OutputBudgetLogger(engine, spent, budget, assistant_message_idx)`).
pub type OutputBudgetLogger =
    Arc<dyn Fn(&CallCx, &dyn TurnState, i64, i64, i64) -> Result<(), PortError> + Send + Sync>;

/// Close the wind-down out, when it has one last thing to say
/// (`WindDownFinalizer`).
pub type WindDownFinalizer =
    Arc<dyn Fn(&CallCx, &dyn TurnState) -> Result<Option<TurnEvent>, PortError> + Send + Sync>;

/// The callables [`RunCeilingsPolicy`] is built from, by their names in the
/// reference's constructor.
pub struct RunCeilingsArgs {
    /// Whether the run used up its tool-call budget.
    pub tool_call_budget_reached: RunPredicate,
    /// Whether the run's deadline passed.
    pub deadline_reached: RunPredicate,
    /// Whether the run has a terminal tool's result.
    pub has_terminal_tool_result: RunPredicate,
    /// Whether the run has a final answer.
    pub has_final_answer: RunPredicate,
    /// Starts the wind-down.
    pub enter_wind_down: WindDownEntry,
    /// The wind-down's budget.
    pub wind_down_budget: WindDownBudget,
    /// Ends the run with a model failure.
    pub llm_terminal: TerminalEmitter,
    /// Whether a tool precondition can no longer be met.
    pub precondition_exhausted: RunPredicate,
    /// Drives the terminal of a precondition that burnt its attempts.
    pub precondition_terminal: EventSource,
    /// Whether the wind-down is armed.
    pub wind_down_armed: RunPredicate,
    /// Finalises the wound-down run.
    pub wind_down_finalize: WindDownFinalizer,
    /// Pairs orphan calls with results.
    pub pair_orphans: HistoryAppender,
    /// Emits a state transition.
    pub transition_event: TransitionEmitter,
    /// Emits the closing `message_stop`.
    pub message_stop: MessageStopEmitter,
    /// Logs that the output budget is used up.
    pub log_output_budget_exhausted: OutputBudgetLogger,
}

/// Read the bounds of a run and start the wind-down that answers them.
pub struct RunCeilingsPolicy {
    args: RunCeilingsArgs,
}

impl RunCeilingsPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "run_ceilings";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 2] =
        [TurnCoordinate::TurnStart, TurnCoordinate::TurnBudget];

    /// The policy of `args`.
    pub fn new(args: RunCeilingsArgs) -> Self {
        Self { args }
    }

    // -- the bounds read before an assistant message opens -------------------

    async fn before_the_message(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> super::PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        // The bound that fires first on a run that is working rather than
        // spiralling, and the one that used to do nothing: it appended a
        // paragraph of English asking the agent to wrap up, said in the same
        // breath that tools still ran, and the agent made another eighteen
        // calls. Reaching it now starts the wind-down, so the NEXT turn has no
        // tools to make a nineteenth call with.
        if (args.tool_call_budget_reached)(cx, engine)? {
            self.wind_down(cx, turn, soft_stop::CAUSE_TOOL_CALL_BUDGET, out)
                .await?;
            if turn.outcome.snapshot().directive != TurnDirective::Proceed {
                return Ok(());
            }
        }

        // A spiral that re-emits a large truncated tool call burns output
        // tokens every round and, with unbounded history, eventually trips the
        // provider's context-length ceiling. Reaching this starts the
        // wind-down; reaching it AGAIN, with the wind-down already running and
        // out of turns, ends the run before it degrades into that ceiling. A
        // budget of zero disables the guard.
        let budget = engine.rc(cx)?.run_max_output_tokens_budget;
        let spent = engine.total_usage(cx)?.output_tokens;
        if budget > 0 && spent > budget && !engine.is_terminal(cx)? {
            let idx = turn.flags.with(|flags| flags.assistant_message_idx);
            (args.log_output_budget_exhausted)(cx, engine, spent, budget, idx)?;
            self.wind_down(cx, turn, soft_stop::CAUSE_OUTPUT_TOKEN_BUDGET, out)
                .await?;
            if turn.outcome.snapshot().directive != TurnDirective::Proceed {
                return Ok(());
            }
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "run_output_token_budget_exhausted".to_owned();
            });
            let error = llm_port_error(LlmError::new(
                LlmErrorKind::MaxOutputTokensExhausted,
                format!(
                    "run_max_output_tokens_budget exhausted ({spent} > {budget} output tokens) \u{2014} terminating before the context-length ceiling"
                ),
                None,
                None,
            ));
            (args.llm_terminal)(cx, engine, &error, "run_output_token_budget_exhausted", out)
                .await?;
            return Ok(());
        }

        // A run-level tool precondition that burnt its attempt budget ends the
        // run. Read at the top of every iteration - before another attempt is
        // spent, and before the run can reach any completion path - because a
        // caller who asked for a precondition and did not get one has been
        // lied to, and answering anyway is the failure the mechanism exists to
        // prevent. Inert for a run that carries no preconditions.
        if (args.precondition_exhausted)(cx, engine)? && !engine.is_terminal(cx)? {
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "tool_precondition_exhausted".to_owned();
            });
            (args.precondition_terminal)(cx, engine, out).await?;
        }
        Ok(())
    }

    // -- the bounds read once the message is counted -------------------------

    async fn at_the_turn_cap(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> super::PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        if turn.flags.with(|flags| flags.assistant_message_idx) > turn.turn_budget {
            return self.spent_turn_budget(cx, turn, out).await;
        }
        // The failure the wall clock guards: the run produced a good answer and
        // was killed by an external reaper before it got round to delivering
        // it. Reaching the deadline starts the same wind-down the other bounds
        // start, so "the run was cut short" reads the same in the transcript
        // whichever bound did it. Inert when no deadline is set, and the
        // wind-down's own arming latch is durable, so a run resumed near or
        // past its deadline does not start a second one.
        if (self.args.deadline_reached)(cx, engine)? {
            self.wind_down(cx, turn, soft_stop::CAUSE_DEADLINE, out)
                .await?;
        }
        Ok(())
    }

    async fn spent_turn_budget(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> super::PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let args = &self.args;
        // First time here the budget being spent starts the wind-down. This
        // branch used to hold three mechanisms - a forced artifact seal, a nudge
        // towards the terminal tool, and a synthetic answer the runtime
        // submitted on the model's behalf - each with its own latch. The
        // wind-down subsumes all three: the sealer stays on the narrowed
        // surface while a file is open, the notice is the nudge, and the answer
        // is written by the model rather than assembled out of its last words.
        self.wind_down(cx, turn, soft_stop::CAUSE_MAX_TURNS, out)
            .await?;
        if turn.outcome.snapshot().directive != TurnDirective::Proceed {
            return Ok(());
        }

        // Second time here: the wind-down was given its turns and produced no
        // answer, or it is switched off. If a typed stream error is what started
        // it and the run is still unanswered, that error is the run's outcome -
        // surfacing it beats completing silently on a budget the error is the
        // reason we ran out of. Only if the wind-down produced nothing, though:
        // one that got the model to write its answer did the job it exists for,
        // and re-raising the upstream failure over that answer would report a
        // run that answered as a run that failed.
        turn.outcome
            .with(|outcome| outcome.directive = TurnDirective::EndTurn);
        if let Some((error, kind)) = &turn.stored_stream_error
            && !(args.has_terminal_tool_result)(cx, engine)?
            && !(args.has_final_answer)(cx, engine)?
        {
            turn.outcome.with(|outcome| outcome.reason = kind.clone());
            (args.llm_terminal)(cx, engine, error, kind, out).await?;
            return Ok(());
        }

        // Exhaustion, not a successful completion: route to the FAILURE-class
        // terminal so nothing downstream scores a budget-exhausted run green. A
        // run that got here THROUGH the wind-down says so, because being told to
        // stop and given turns to finish in is a different fact about a run than
        // simply running out of them.
        //
        // The transition happens BEFORE the stop frame, as at every other
        // failure seam: the consumer of this stream reads the run's state while
        // handling that frame, and a transition placed after it runs only on the
        // next pull, which is the end of the stream.
        let from_state = engine.state(cx)?;
        // Pair any tool_use the budget-spent turn appended and never got a
        // result for; without this the snapshot carries an orphan and every
        // later request forward-fills an opaque synthetic in its place.
        (args.pair_orphans)(cx, engine)?;
        let stopped = (args.wind_down_armed)(cx, engine)?;
        let finalized = (args.wind_down_finalize)(cx, engine)?;
        if let Some(finalized) = finalized {
            out.emit(finalized).await?;
        }
        engine.transition_to(cx, LoopState::Failed)?;
        let reason = if stopped {
            "soft_stop_exhausted"
        } else {
            "max_turns_exhausted"
        };
        turn.outcome
            .with(|outcome| outcome.reason = reason.to_owned());
        out.emit((args.transition_event)(
            cx,
            engine,
            from_state,
            LoopState::Failed,
            reason,
        )?)
        .await?;
        let stop_reason = if stopped {
            soft_stop::STOP_REASON
        } else {
            StopReason::MaxTurns.as_str()
        };
        out.emit((args.message_stop)(cx, engine, stop_reason)?)
            .await?;
        Ok(())
    }

    /// Start the wind-down, or say nothing when it cannot be started.
    async fn wind_down(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        cause: &str,
        out: &mut dyn EventSink,
    ) -> super::PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let events = (self.args.enter_wind_down)(cx, engine, cause, None, None)?;
        if events.is_empty() {
            return Ok(());
        }
        for event in events {
            out.emit(event).await?;
        }
        let idx = turn.flags.with(|flags| flags.assistant_message_idx);
        let budget = (self.args.wind_down_budget)(cx, engine, idx)?;
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.turn_budget = Some(budget);
            outcome.rebuild_context = true;
            outcome.reason = cause.to_owned();
        });
        await_port(cx, engine.persist_snapshot(cx)).await?;
        Ok(())
    }
}

impl NativeTurnPolicy for RunCeilingsPolicy {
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
            if turn.coordinate == TurnCoordinate::TurnStart {
                return self.before_the_message(cx, turn, out).await;
            }
            self.at_the_turn_cap(cx, turn, out).await
        })
    }
}
