// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/empty_completion.py @ 0e80b0c.
//!
//! The guard on a finish that delivered nothing, and the finish itself.
//!
//! The model ended its turn with a stop and emitted no text, no tool call and
//! no reasoning, on a run that has neither a visible answer nor a terminal tool
//! result. Sealing that as completed loses the turn silently: nothing was
//! appended to history, so a reload shows a finished run with no answer in it.
//!
//! So the run gets a bounded number of further attempts, and when that budget
//! is spent it fails loudly rather than reporting an empty turn as a clean
//! answer. A turn that already delivered an answer - or carried text or
//! reasoning, or was sealed by a terminal tool result - never reaches the guard
//! at all, which is what keeps it from competing with the floor under a short
//! answer.
//!
//! The voluntary finish itself lives here too, at every seam a run can reach it
//! from: the guard's whole purpose is to decide whether this finish may happen.

use futures::future::BoxFuture;

use super::{
    EventSink, EventSource, HistoryAppender, NativeTurnPolicy, PolicyResult, RunFn, RunPredicate,
    StateChangeEmitter,
};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;

/// A terminal, or a completion, driven as a stream of events
/// (`TerminalEmitter`).
pub type TerminalEmitter = EventSource;

/// How many re-drives this run has already spent (`RedriveCount`).
pub type RedriveCount = RunFn<i64>;

/// The callables [`EmptyCompletionGuardPolicy`] is built from, by their names
/// in the reference's constructor.
pub struct EmptyCompletionGuardArgs {
    /// Whether the run has a terminal tool's result.
    pub has_terminal_tool_result: RunPredicate,
    /// Whether the run has a final answer.
    pub has_final_answer: RunPredicate,
    /// How many re-drives the run spent.
    pub redrives_spent: RedriveCount,
    /// Charges one re-drive.
    pub charge_redrive: HistoryAppender,
    /// Appends the nudge of a re-drive.
    pub append_redrive_nudge: HistoryAppender,
    /// Ends the run on an empty completion.
    pub empty_terminal: TerminalEmitter,
    /// Ends the run as a voluntary completion.
    pub voluntary_completion: TerminalEmitter,
    /// Emits the state change.
    pub state_change: StateChangeEmitter,
}

/// Refuse a finish that delivered nothing, until the budget runs out.
pub struct EmptyCompletionGuardPolicy {
    args: EmptyCompletionGuardArgs,
}

impl EmptyCompletionGuardPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "empty_completion_guard";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 2] = [
        TurnCoordinate::VoluntaryFinish,
        TurnCoordinate::TerminalToolFinish,
    ];

    /// The policy of `args`.
    pub fn new(args: EmptyCompletionGuardArgs) -> Self {
        Self { args }
    }

    fn is_empty(&self, cx: &CallCx, turn: &TurnContext) -> Result<bool, PortError> {
        let engine: &dyn TurnState = &*turn.engine;
        Ok(engine.rc(cx)?.empty_completion_guard_enabled
            && !turn.text_emitted
            && !turn.reasoning_emitted
            && !(self.args.has_terminal_tool_result)(cx, engine)?
            && !(self.args.has_final_answer)(cx, engine)?)
    }
}

impl NativeTurnPolicy for EmptyCompletionGuardPolicy {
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
            if turn.coordinate == TurnCoordinate::VoluntaryFinish && self.is_empty(cx, turn)? {
                let rc = engine.rc(cx)?;
                if (args.redrives_spent)(cx, engine)? < rc.empty_completion_guard_max_redrives {
                    (args.charge_redrive)(cx, engine)?;
                    (args.append_redrive_nudge)(cx, engine)?;
                    turn.outcome.with(|outcome| {
                        outcome.directive = TurnDirective::RestartTurn;
                        outcome.extra_turn = true;
                        outcome.rebuild_context = true;
                        outcome.reason = "empty_completion_redrive".to_owned();
                    });
                    out.emit((args.state_change)(cx, engine, "empty_completion_redrive")?)
                        .await?;
                    return Ok(());
                }
                // The budget is spent and there is still no answer. Fail out
                // loud rather than sealing a silent empty completion.
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = "empty_completion_exhausted".to_owned();
                });
                (args.empty_terminal)(cx, engine, out).await?;
                return Ok(());
            }
            (args.voluntary_completion)(cx, engine, out).await
        })
    }
}
