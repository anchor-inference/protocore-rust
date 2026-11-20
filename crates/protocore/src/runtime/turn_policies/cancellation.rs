// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/cancellation.py @ 0e80b0c.
//!
//! The run was told to stop, and the turn is in the middle of something.
//!
//! A cancel arrives on a different task than the one driving the turn, so it
//! can land in any await the turn is holding: the hook round-trip before the
//! dispatch loop opens, a tool's own run, a snapshot persist, the gather of a
//! parallel batch. The loop therefore asks this policy at every seam where the
//! next step would be a NEW side effect, and the guarantee it is asking about
//! is exactly that one - a call already dispatched keeps its real result, and
//! nothing new is dispatched once a stop has been seen.
//!
//! What "stop" then MEANS is the one decision here. Every call already in the
//! transcript without a result is paired with a synthetic error, so the
//! snapshot a resume picks up is a readable transcript rather than a set of
//! questions nobody answered; the run moves to its cancelled terminal, and the
//! reason travels with it.

use futures::future::BoxFuture;

use super::{EventSink, EventSource, NativeTurnPolicy, PolicyResult};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::drive::CallCx;

/// End a turn that has been told to stop, before it does anything else.
///
/// `teardown` pairs what the turn abandoned and drives the run to its
/// cancelled terminal (`CancelTeardown`).
pub struct CancellationPolicy {
    teardown: EventSource,
}

impl CancellationPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "cancellation";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::CancelCheckpoint];

    /// The policy that ends a stopped turn with `teardown`.
    pub fn new(teardown: EventSource) -> Self {
        Self { teardown }
    }
}

impl NativeTurnPolicy for CancellationPolicy {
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
            if !turn.engine.stop_requested(cx)? {
                return Ok(());
            }
            (self.teardown)(cx, &*turn.engine, out).await?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "stop_requested".to_owned();
            });
            Ok(())
        })
    }
}
