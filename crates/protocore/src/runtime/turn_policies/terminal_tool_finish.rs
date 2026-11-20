// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/terminal_tool_finish.py @ 0e80b0c.
//!
//! The run ended because the model called the tool that ends runs.
//!
//! Three dispatch paths can reach this ending - the serial one, the parallel
//! fan-out, and the recovery path that dispatches what a truncated message left
//! usable - and each of them used to write the ending out again in its own
//! words, which is how they came to differ: one paired the calls it never got
//! to and the others did not.
//!
//! The ending is one decision, so it is one policy. It pairs every tool_use
//! the turn will never answer, and then seals the run. A host that installs its
//! own policy under this name replaces the seal outright - which is the point
//! of substitution, and why the core does not also seal behind it.

use futures::future::BoxFuture;

use super::{EventSink, HistoryAppender, NativeTurnPolicy, PolicyResult};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate, TurnDirective};
use crate::ports::drive::CallCx;
use crate::runtime::loop_state::LoopState;

/// Pair what the turn abandoned, then seal the run it completed.
pub struct TerminalToolFinishPolicy {
    pair_orphans: HistoryAppender,
}

impl TerminalToolFinishPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "terminal_tool_finish";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::TerminalToolFinish];

    /// `pair_orphans` is `Callable[[Any], None]`.
    pub fn new(pair_orphans: HistoryAppender) -> Self {
        Self { pair_orphans }
    }
}

impl NativeTurnPolicy for TerminalToolFinishPolicy {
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
        _out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            // The dispatch loop stopped on the terminal result, so any sibling
            // call already in the transcript has no result and never will. The
            // outbound wire repair would forward-fill an opaque placeholder so
            // a re-stream does not fail, but the durable transcript would keep
            // the orphan, and a reader of it draws a call never answered.
            (self.pair_orphans)(cx, &*turn.engine)?;
            turn.engine.transition_to(cx, LoopState::Completed)?;
            turn.outcome.with(|outcome| {
                outcome.directive = TurnDirective::EndTurn;
                outcome.reason = "terminal_tool_completed".to_owned();
            });
            // The seal has nothing to say on the wire.
            Ok(())
        })
    }
}
