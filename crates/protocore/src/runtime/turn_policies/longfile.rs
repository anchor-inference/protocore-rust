// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/longfile.py @ 5e0f073.
//!
//! Converging a large file the model is writing in pieces.
//!
//! Two decisions, one subject. A turn that ended with no progress on a file the
//! model is part-way through writing gets the next tool forced - append more,
//! or seal what is there - instead of being allowed to drift. And a run that is
//! about to finish while a truncation-gated file sits unsealed gets that file
//! sealed first, because a run whose visible outcome is half a file is a run
//! that failed quietly.
//!
//! Both were calls sitting inline in the turn driver, at six places, each with
//! the same three lines of bookkeeping after it. What the decision IS lives
//! where it always did - the convergence module and the two drivers this policy
//! is handed at construction. What moved is the decision to consult it, and the
//! six copies of what to do with the answer.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::{EventSink, EventSource, NativeTurnPolicy, PolicyResult, PolicyStop};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;

/// Seal an unsealed file at a finish (`LongFileSeal`). Takes the run itself -
/// more than the policy's own narrowed view of it - because sealing dispatches
/// a tool, and dispatch is the loop's, not the policy's.
pub type LongFileSeal = EventSource;

/// Advance the stall clock and, on a stall, force the next tool
/// (`LongFileDrive`). The reference yields its events and then one `bool`:
/// whether a tool was forced. Here the events go to the sink and the `bool` is
/// the return value.
pub type LongFileDrive = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, Result<bool, PolicyStop>>
        + Send
        + Sync,
>;

/// A [`LongFileDrive`] from a closure.
pub fn long_file_drive<F>(f: F) -> LongFileDrive
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, Result<bool, PolicyStop>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// Force the next tool on a stalled file, and seal one left unsealed.
pub struct LongFileConvergencePolicy {
    seal: LongFileSeal,
    drive: LongFileDrive,
}

impl LongFileConvergencePolicy {
    /// The policy's name.
    pub const NAME: &'static str = "longfile_convergence";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 3] = [
        TurnCoordinate::TurnEnd,
        TurnCoordinate::VoluntaryFinish,
        TurnCoordinate::TerminalToolFinish,
    ];

    /// The policy that seals with `seal` and forces the next tool with `drive`.
    pub fn new(seal: LongFileSeal, drive: LongFileDrive) -> Self {
        Self { seal, drive }
    }

    async fn converge(
        &self,
        cx: &CallCx,
        turn: &TurnContext,
        out: &mut dyn EventSink,
    ) -> Result<(), PolicyStop> {
        let forced = (self.drive)(cx, &*turn.engine, out).await?;
        if !forced {
            return Ok(());
        }
        // A forced turn at the message-budget boundary must be GRANTED its
        // slot, or the next iteration exceeds the budget and the forced stream
        // is killed by the turn cap before the model can answer it - the
        // forced-round budget charged and history mutated, with no output.
        turn.outcome.with(|outcome| {
            outcome.extra_turn = true;
            outcome.reason = "longfile_forced".to_owned();
        });
        if turn.dispatched_tools {
            // The loop rebuilds the context on its own way round from a turn
            // that dispatched tools, so asking it to restart here would skip
            // the wake events and the steering that rebuild is bracketed by.
            return Ok(());
        }
        turn.outcome.with(|outcome| {
            outcome.directive = TurnDirective::RestartTurn;
            outcome.rebuild_context = true;
        });
        Ok(())
    }
}

impl NativeTurnPolicy for LongFileConvergencePolicy {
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
            if turn.coordinate == TurnCoordinate::TurnEnd {
                return self.converge(cx, turn, out).await;
            }
            // Every other coordinate this policy sits at is a finish, and a
            // finish is where an unsealed file is sealed. It runs BEFORE the
            // policies that ask whether the turn produced anything, because a
            // seal produces a terminal tool result and they must see it.
            (self.seal)(cx, &*turn.engine, out).await
        })
    }
}
