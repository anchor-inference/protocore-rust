// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/terminal_nudge.py @ 0e80b0c.
//!
//! The push towards the run's terminal tool.
//!
//! Two different runs reach the end of a turn without having called it, and
//! they need opposite things.
//!
//! A run that has written its answer owes the call and nothing else. It is not
//! told so - it is made to: every request from here on is constrained to a tool
//! call (see `runtime::forced_terminal` for the modes), nothing is appended to
//! the transcript, nothing asks the model to "continue", and no text from a
//! forced turn reaches the reader. A request that comes back without the call
//! is retried on a bounded budget, and when the budget is spent the run
//! completes on the answer it already delivered.
//!
//! The forcing steps aside when the model has to act rather than seal: a gate
//! refused the call and asked for a better answer, a message arrived for the
//! model, or the any-tool request that follows a missing-work refusal was
//! answered with work. Stepping aside for a question spends from the same
//! budget; stepping aside for work does not spend again, because the request
//! that produced the work was already charged.
//!
//! A run that has written nothing is different: the terminal call cannot be
//! forced on it, because the answer it still owes is prose and a forced tool
//! call cannot write any. That run is told, once, in words, and gets one more
//! message to write the answer. Once, because a second telling never produced a
//! different answer and a run that keeps being told burns its budget on being
//! told. When it does write the answer, the first case takes over.
//!
//! The latch that spends the single telling is turn-local state the loop can
//! still see; the forcing's own state is the run's, snapshot-persisted, and
//! everything else about the decision is here.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::{
    EventSink, HistoryAppender, MaybeStrFn, NativeTurnPolicy, PolicyResult, RunFn, RunPredicate,
    StateChangeEmitter,
};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;

// The names of `runtime/forced_terminal.py` this policy reads (the module
// belongs to the dispatch area; these are the pin's values).

/// A request constrained to the terminal tool.
pub const MODE_TERMINAL: &str = "terminal";
/// A request constrained to any tool call.
pub const MODE_ANY_TOOL: &str = "any_tool";
/// The first forcing.
pub const REASON_FORCED: &str = "terminal_tool_forced";
/// A retry of the forcing.
pub const REASON_RETRY: &str = "terminal_tool_forced_retry";
/// Every attempt the run may spend is spent.
pub const REASON_EXHAUSTED: &str = "terminal_tool_forced_exhausted";
/// The terminal tool can no longer be called.
pub const REASON_UNAVAILABLE: &str = "terminal_tool_unavailable";

/// Complete the run on the delivered answer, saying why (`complete`); its
/// events go to the sink.
pub type CompleteWithReason = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// A [`CompleteWithReason`] from a closure.
pub fn complete_with_reason<F>(f: F) -> CompleteWithReason
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a str,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// What the policy may ask and do about a terminal call it forces
/// (`ForcedTerminalCall`).
#[derive(Clone)]
pub struct ForcedTerminalCall {
    /// The run's answer is written after its latest work.
    pub answer_delivered: RunPredicate,
    /// The terminal tool is a tool this run can still call.
    pub tool_registered: RunPredicate,
    /// Start forcing; true when the forcing was not already on.
    pub arm: RunFn<bool>,
    /// The forcing is on.
    pub armed: RunPredicate,
    /// Lift the forcing without giving back what it spent.
    pub release: HistoryAppender,
    /// The transcript ends in a message asking the model something.
    pub question_pending: RunPredicate,
    /// The last forced turn called a tool other than the terminal one.
    pub working_again: RunPredicate,
    /// The terminal tool refused its last call because work is missing (the
    /// refusal carries the needs-work marker), for the first time.
    pub work_requested: RunPredicate,
    /// The host wants the one-time write-first telling before a seal, and the
    /// run has written no file with a write tool it has.
    pub write_first_before_sealing: RunPredicate,
    /// A run-level precondition owns the next request's forced slot.
    pub slot_taken: RunPredicate,
    /// Spend one attempt.
    pub charge: RunFn<i64>,
    /// Set the mode of the request about to open (`None`: not forced).
    pub set_mode: MaybeStrFn<()>,
    /// Every attempt the run may spend is spent.
    pub exhausted: RunPredicate,
    /// Complete the run on the delivered answer, saying why.
    pub complete: CompleteWithReason,
}

/// Force the terminal call after an answer; ask for the answer before one.
pub struct TerminalNudgePolicy {
    required: RunPredicate,
    append: HistoryAppender,
    state_change: StateChangeEmitter,
    forced: ForcedTerminalCall,
}

impl TerminalNudgePolicy {
    /// The policy's name.
    pub const NAME: &'static str = "terminal_nudge";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 2] =
        [TurnCoordinate::TurnStart, TurnCoordinate::FinishNudge];

    /// The policy over the engine's terminal-tool callables.
    pub fn new(
        required: RunPredicate,
        append: HistoryAppender,
        state_change: StateChangeEmitter,
        forced: ForcedTerminalCall,
    ) -> Self {
        Self {
            required,
            append,
            state_change,
            forced,
        }
    }

    /// Choose the forced request's mode, lift the forcing, or end the run.
    ///
    /// Every forced request and every lifting for a question spends from one
    /// budget, and the budget is read before anything else. A lifting for work
    /// spends nothing itself, but it can only follow a charged any-tool request
    /// (or a precondition turn its own budget bounds) - so neither a gate that
    /// keeps refusing the call nor a model that keeps resuming work can cycle
    /// through here for free.
    async fn before_the_request(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        let forced = &self.forced;
        if !(forced.armed)(cx, engine)? {
            return Ok(());
        }
        if !(self.required)(cx, engine)? {
            // The call landed; nothing is owed.
            (forced.release)(cx, engine)?;
            return Ok(());
        }
        if (forced.exhausted)(cx, engine)? {
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = REASON_EXHAUSTED.to_owned();
            });
            (forced.complete)(cx, engine, REASON_EXHAUSTED, out).await?;
            return Ok(());
        }
        if !(forced.tool_registered)(cx, engine)? {
            // The terminal tool can no longer be called at all; the answer
            // stands, and nothing is gained by asking for more of it.
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = REASON_UNAVAILABLE.to_owned();
            });
            (forced.complete)(cx, engine, REASON_UNAVAILABLE, out).await?;
            return Ok(());
        }
        if (forced.question_pending)(cx, engine)? {
            // A gate refused the call and says why, or someone asked the model
            // something. A forced call can answer neither, so this request goes
            // out free and its text is the reader's; the answer it produces
            // arms the forcing again on what is left of the budget.
            (forced.charge)(cx, engine)?;
            (forced.release)(cx, engine)?;
            return Ok(());
        }
        if (forced.working_again)(cx, engine)? {
            // The model answered a required call with work rather than the
            // terminal call. Not charged here: the request that produced the
            // work was a charged any-tool request - the only forced mode that
            // admits another tool - or a precondition's turn, which its own
            // budget bounds. The work is the model's to finish, and its next
            // answer arms the forcing again.
            (forced.release)(cx, engine)?;
            return Ok(());
        }
        if (forced.slot_taken)(cx, engine)? {
            (forced.set_mode)(cx, engine, None)?;
            return Ok(());
        }
        let mode = if (forced.work_requested)(cx, engine)? {
            MODE_ANY_TOOL
        } else {
            MODE_TERMINAL
        };
        (forced.charge)(cx, engine)?;
        (forced.set_mode)(cx, engine, Some(mode))?;
        Ok(())
    }

    async fn at_the_finish(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        let engine: &dyn TurnState = &*turn.engine;
        if !(self.required)(cx, engine)? {
            return Ok(());
        }
        let forced = &self.forced;
        let nudge_used = || turn.flags.with(|flags| flags.terminal_nudge_used);
        let mut seal = (forced.armed)(cx, engine)? || (forced.answer_delivered)(cx, engine)?;
        if seal
            && !(forced.armed)(cx, engine)?
            && !nudge_used()
            && (forced.write_first_before_sealing)(cx, engine)?
        {
            // The host asked for the write-first telling to come before the
            // seal: the prose may only announce a file the run never wrote, and
            // the telling is what gets it written. Once, like any telling; the
            // answer the model ends on after it is sealed by force.
            seal = false;
        }
        if seal {
            if !(forced.tool_registered)(cx, engine)? {
                // The run can never make the call it owes, so there is nothing
                // to force and nothing to wait for: the answer stands.
                turn.outcome.with(|outcome| {
                    outcome.directive = TurnDirective::EndTurn;
                    outcome.reason = REASON_UNAVAILABLE.to_owned();
                });
                (forced.complete)(cx, engine, REASON_UNAVAILABLE, out).await?;
                return Ok(());
            }
            let first = (forced.arm)(cx, engine)?;
            let reason = if first { REASON_FORCED } else { REASON_RETRY };
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::RestartTurn;
                outcome.extra_turn = true;
                outcome.rebuild_context = true;
                outcome.reason = reason.to_owned();
            });
            out.emit((self.state_change)(cx, engine, reason)?).await?;
            return Ok(());
        }
        if nudge_used() {
            return Ok(());
        }
        turn.flags.with(|flags| flags.terminal_nudge_used = true);
        (self.append)(cx, engine)?;
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.extra_turn = true;
            outcome.rebuild_context = true;
            outcome.reason = "terminal_tool_nudge".to_owned();
        });
        out.emit((self.state_change)(cx, engine, "terminal_tool_nudge")?)
            .await?;
        Ok(())
    }
}

impl NativeTurnPolicy for TerminalNudgePolicy {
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
                return self.before_the_request(cx, turn, out).await;
            }
            self.at_the_finish(cx, turn, out).await
        })
    }
}
