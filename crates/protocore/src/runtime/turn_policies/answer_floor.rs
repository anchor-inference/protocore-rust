// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/answer_floor.py @ 0e80b0c.
//!
//! The floor under an answer that ends a run.
//!
//! A run that delegated work, produced files and then said forty characters
//! about them has not answered. Neither has one whose whole answer is the path
//! of a file the reader cannot open. Both used to complete here, quietly, as
//! successes - the gate that catches this at the tool seam never sees a turn
//! that called no tool.
//!
//! So the same floor applies at this completion, and the two failures are told
//! apart because they cost different things. An answer that is merely too short
//! spends the run's single durable repair, so the test fires at most once
//! across both paths. An answer that is a pointer draws on a budget of its own,
//! because one repair turn was measured to detect that failure without fixing
//! it. Both are bounded, so neither can loop.
//!
//! And when the floor does not take the completion, the pointer refusal is
//! released: a run that spent its whole budget and still hands the reader a
//! filing notice is the one outcome this mechanism exists to make visible.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Map;

use super::{
    EventSink, HistoryAppender, NativeTurnPolicy, PolicyResult, RunPredicate, StateChangeEmitter,
    await_port,
};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;

/// What makes an answer a pointer: the path it names, and the two sizes that
/// make the case (`PointerEvidence`).
pub type PointerEvidence = (String, i64, i64);

/// Read the pointer evidence over the answer window, before anything is added
/// (`PointerReader`); `None` when the answer is not a pointer.
pub type PointerReader = Arc<
    dyn Fn(&CallCx, &dyn TurnState) -> Result<Option<PointerEvidence>, PortError> + Send + Sync,
>;

/// Charge one attempt of the pointer budget; returns which attempt this was
/// (`AttemptCharge`).
pub type AttemptCharge = super::RunFn<i64>;

/// Say, in the run's log, which of the two tests fired and what it measured
/// (`RepairLogger`); the number is the attempt (0 for the short answer).
pub type RepairLogger = Arc<
    dyn Fn(&CallCx, &dyn TurnState, Option<&PointerEvidence>, i64) -> Result<(), PortError>
        + Send
        + Sync,
>;

/// The callables [`AnswerFloorPolicy`] is built from, by their names in the
/// reference's constructor.
pub struct AnswerFloorArgs {
    /// Whether the floor applies to the run now.
    pub applies: RunPredicate,
    /// Reads the pointer the answer gives in place of content.
    pub pointer: PointerReader,
    /// Charges the run's one pointer repair.
    pub charge_pointer: AttemptCharge,
    /// Appends the corrective turn that asks for the content behind a pointer.
    pub release_pointer: HistoryAppender,
    /// Spends the run's one short-answer repair.
    pub spend_short_answer_repair: HistoryAppender,
    /// Appends the corrective turn of a short answer.
    pub append_repair: HistoryAppender,
    /// Logs the repair.
    pub log: RepairLogger,
    /// Emits the state change of the repair.
    pub state_change: StateChangeEmitter,
}

/// Refuse a completion whose answer nobody can read, once.
pub struct AnswerFloorPolicy {
    args: AnswerFloorArgs,
}

impl AnswerFloorPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "answer_floor";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::AnswerFloor];
    /// The reason a refusal carries, and the name of the state change.
    pub const REASON: &'static str = "finalize_prose_gate_plain_stop_repair";

    /// The policy of `args`.
    pub fn new(args: AnswerFloorArgs) -> Self {
        Self { args }
    }
}

impl NativeTurnPolicy for AnswerFloorPolicy {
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
            let repair_text = if (args.applies)(cx, engine)? {
                engine.prompt_text(cx, "finalize_prose_gate_repair", Map::new())?
            } else {
                String::new()
            };
            if repair_text.is_empty() {
                // Either the floor did not fire, or the repair it would inject
                // is empty - and an empty user turn is worse than no repair, so
                // the latch stays unspent and the attempt uncharged, exactly as
                // when the gate is off. Release the pointer refusal on the way
                // past.
                (args.release_pointer)(cx, engine)?;
                return Ok(());
            }
            // Read the evidence BEFORE anything is appended: the measurement is
            // taken over the answer window, and the repair turn is part of
            // history the moment it lands.
            let pointer = (args.pointer)(cx, engine)?;
            let mut attempt = 0;
            if pointer.is_none() {
                (args.spend_short_answer_repair)(cx, engine)?;
            } else {
                attempt = (args.charge_pointer)(cx, engine)?;
            }
            (args.append_repair)(cx, engine)?;
            // Persist immediately after the latch and the injection, so a crash
            // or a resume onto another process in the gap can lose neither the
            // latch (and re-fire the repair) nor the correction.
            await_port(cx, engine.persist_snapshot(cx)).await?;
            (args.log)(cx, engine, pointer.as_ref(), attempt)?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::RestartTurn;
                outcome.extra_turn = true;
                outcome.rebuild_context = true;
                outcome.reason = Self::REASON.to_owned();
            });
            out.emit((args.state_change)(cx, engine, Self::REASON)?)
                .await?;
            Ok(())
        })
    }
}
