// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/repeat_guard.py @ 0e80b0c.
//!
//! A round that came back, and whether it is work or a model repeating itself.
//!
//! Two questions are asked of every usable round before anything is read off
//! it, and they are the same question at two scales. Did the model just say the
//! same thing twice inside one message - the "and then, and then, and then" a
//! stream falls into when it has run out of anything to add? And is it asking,
//! again, for a call it has already made with exactly these arguments?
//!
//! Both are answered with a threshold and a consequence, and the consequence is
//! the sharp part: past a bound the run stops honouring what the model asked
//! for. Discarding a model's tool calls is an opinion about the model, with its
//! own configured bound, so it belongs to a policy and not to the loop that
//! happens to hold the round.
//!
//! The stripping of the repeated tail is not here. Rewriting the buffers of a
//! round in flight is the loop's own bookkeeping, offered to this policy as one
//! probe that says what it removed.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::{EventSink, NativeTurnPolicy, PolicyResult, RunCounter};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate};
use crate::contracts::types::ToolCall;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;

/// Split calls into the ones the run will make and the events for the rest
/// (`IdenticalCallFilter`); the number is how many nudges are spent.
pub type IdenticalCallFilter = Arc<
    dyn Fn(
            &CallCx,
            &dyn TurnState,
            &[ToolCall],
            i64,
        ) -> Result<(Vec<ToolCall>, Vec<TurnEvent>), PortError>
        + Send
        + Sync,
>;

/// The envelope that tells the reader a repeated tail was taken off a round
/// (`GuardEvent`): the kind, the nudge index and the stripped characters.
pub type GuardEvent = Arc<
    dyn Fn(&CallCx, &dyn TurnState, &str, i64, i64) -> Result<TurnEvent, PortError> + Send + Sync,
>;

/// Refuse a round that is repeating rather than working.
pub struct StreamLoopGuardPolicy {
    nudges: RunCounter,
    block_identical: IdenticalCallFilter,
    guard_event: GuardEvent,
}

impl StreamLoopGuardPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "stream_loop_guard";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::StreamSettled];

    /// The policy over the engine's loop guard.
    pub fn new(
        nudges: RunCounter,
        block_identical: IdenticalCallFilter,
        guard_event: GuardEvent,
    ) -> Self {
        Self {
            nudges,
            block_identical,
            guard_event,
        }
    }
}

impl NativeTurnPolicy for StreamLoopGuardPolicy {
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
            let mut calls: Vec<ToolCall> = turn.pending_tool_calls.clone();
            if let Some((kind, stripped_chars)) = turn.stream_repeat() {
                let nudge_index = (self.nudges.charge)(cx, engine)?;
                out.emit((self.guard_event)(
                    cx,
                    engine,
                    &kind,
                    nudge_index,
                    stripped_chars,
                )?)
                .await?;
                if nudge_index > engine.rc(cx)?.loop_guard_nudge_max {
                    // Past the bound the nudge has stopped working, and what the
                    // model asked for on this round is part of the loop it is in.
                    // The round keeps its prose; its calls are not made.
                    calls = Vec::new();
                }
            }
            let spent = (self.nudges.read)(cx, engine)?;
            let (executable, blocked) = (self.block_identical)(cx, engine, &calls, spent)?;
            for event in blocked {
                out.emit(event).await?;
            }
            turn.outcome
                .with(|outcome| outcome.tool_calls = Some(executable));
            Ok(())
        })
    }
}
