// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/sibling_walk.py @ 5e0f073.
//!
//! What every dispatch of a message's calls has to agree about.
//!
//! Three places run the calls of one assistant message: the driver's own loop,
//! and the two recovery policies that dispatch what a cut-short message left
//! usable. They ask the same questions in the same order - has a gate held this
//! call, has the answer to an earlier one already ended the batch - and when
//! each of them wrote the questions out in its own words, the copies drifted:
//! one guard was tested against a flag its own walk had cleared, one release on
//! cancel existed in a single copy, and one repair turn was allowed to land in
//! the middle of a batch on two paths out of three.
//!
//! So the questions live here, once, and a new entry into dispatch inherits the
//! answers instead of deriving them again.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use super::{EventSink, PolicyResult, PolicyStop, await_port};
use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::types::{
    MessageRole, SYNTHETIC_RECOVERY_METADATA_KEY, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR, ToolCall,
};
use crate::exec::emitter::Closed;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;

/// Run one tool call, yielding everything it produces (`ToolDispatcher`):
/// its events go to the sink. A sink that answers `Closed` is the reference's
/// abandoned generator: the dispatcher stops and unwinds.
pub type ToolDispatcher = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a ToolCall,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync,
>;

/// A [`ToolDispatcher`] from a closure.
pub fn tool_dispatcher<F>(f: F) -> ToolDispatcher
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            &'a ToolCall,
            &'a mut dyn EventSink,
        ) -> BoxFuture<'a, PolicyResult>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// Record that a call is held at a gate, and return the wait it became
/// (`CallParker(engine, call_id, event=...)`).
pub type CallParker = Arc<
    dyn Fn(&CallCx, &dyn TurnState, &str, Option<&TurnEvent>) -> Result<PendingInterrupt, PortError>
        + Send
        + Sync,
>;

/// True iff the last thing in history is the prose gate's repair turn.
///
/// The veto answers the vetoed call with a non-terminal error and appends a
/// synthetic user turn asking for the answer in prose. A walk that carried on
/// past that would put later sibling results AFTER a user message, and the
/// durable transcript would then read as a batch interrupted by a question
/// nobody asked. Whoever sees this stops the batch and lets the next round
/// carry the correction.
///
/// Pure: it reads the tail of history and nothing else.
pub fn prose_gate_just_injected(cx: &CallCx, engine: &dyn TurnState) -> Result<bool, PortError> {
    let history = engine.history(cx)?;
    Ok(is_prose_gate_repair(history.last()))
}

/// Whether `last`, the last message of a history, is the prose gate's
/// repair turn (`prose_gate_just_injected` over a history already read).
pub fn is_prose_gate_repair(last: Option<&crate::contracts::types::Message>) -> bool {
    let Some(last) = last else {
        return false;
    };
    last.role == MessageRole::User
        && last.metadata.get(SYNTHETIC_RECOVERY_METADATA_KEY)
            == Some(&Value::from(SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR))
}

/// The sink one dispatch runs into: events pass on, and the first
/// `tool_call_pending` is parked and then ends the dispatch.
struct ParkingSink<'s> {
    cx: &'s CallCx,
    engine: &'s dyn TurnState,
    call_id: &'s str,
    park: &'s CallParker,
    parked: &'s mut Vec<PendingInterrupt>,
    out: &'s mut dyn EventSink,
    downstream_closed: bool,
    failure: Option<PortError>,
}

impl EventSink for ParkingSink<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        Box::pin(async move {
            if event.kind == EventType::ToolCallPending {
                // The wait is written durably BEFORE the envelope that
                // announces it leaves the run, and that order is the whole
                // point of doing it here rather than at the call site. A host
                // is entitled to treat the announcement as final: record the
                // pause, release the driver, stop reading. Whatever the run
                // writes after that is written into a generator nobody is
                // consuming any more.
                match (self.park)(self.cx, self.engine, self.call_id, Some(&event)) {
                    Ok(wait) => self.parked.push(wait),
                    Err(error) => {
                        self.failure = Some(error);
                        return Err(Closed);
                    }
                }
                if let Err(error) = await_port(self.cx, self.engine.persist_snapshot(self.cx)).await
                {
                    self.failure = Some(error);
                    return Err(Closed);
                }
                if self.out.emit(event).await.is_err() {
                    self.downstream_closed = true;
                }
                // `return`: the dispatcher is not read any further.
                return Err(Closed);
            }
            if self.out.emit(event).await.is_err() {
                self.downstream_closed = true;
                return Err(Closed);
            }
            Ok(())
        })
    }
}

/// Run one call, parking it instead of finishing it if a gate holds it.
///
/// Whether the call was held is visible as growth of `parked` - the same list
/// the caller announces the whole message's open set from - so the caller needs
/// no second channel for the answer.
pub async fn dispatch_parking_holds(
    cx: &CallCx,
    engine: &dyn TurnState,
    call: &ToolCall,
    dispatch: &ToolDispatcher,
    park: &CallParker,
    parked: &mut Vec<PendingInterrupt>,
    out: &mut dyn EventSink,
) -> PolicyResult {
    let held_before = parked.len();
    let mut sink = ParkingSink {
        cx,
        engine,
        call_id: &call.id,
        park,
        parked,
        out,
        downstream_closed: false,
        failure: None,
    };
    let ran = dispatch(cx, engine, call, &mut sink).await;
    if let Some(error) = sink.failure.take() {
        return Err(PolicyStop::Port(error));
    }
    if sink.downstream_closed {
        return Err(PolicyStop::Closed);
    }
    if sink.parked.len() > held_before {
        // The dispatcher was abandoned at the pending envelope.
        return Ok(());
    }
    ran
}

/// Park one call a gate held inside a fanned-out batch, then re-emit it.
///
/// The fan-out paths do not stream their calls: each one comes back as a
/// finished list of events with the outcome beside it, so a hold registered
/// mid-turn is discovered after the fact rather than at the moment the
/// `tool_call_pending` was produced. Parking it is therefore a walk over that
/// list - record the wait against the FIRST pending event, so the card the host
/// draws carries what the gate said, and emit everything in the order the
/// dispatcher produced it.
///
/// A batch whose events carry no pending envelope at all is still parked, on
/// the call id alone. The alternative reading - the gate held the call but said
/// nothing, so nothing is waiting - is the one that finalises a run over a call
/// no person ever decided.
///
/// The wait is appended to `parked`, the same list the caller announces the
/// whole message's open set from, and it is durable before the envelope that
/// announces it is emitted - for the reason spelled out on
/// [`dispatch_parking_holds`], which a fanned-out batch shares.
pub async fn park_deferred_hold(
    cx: &CallCx,
    engine: &dyn TurnState,
    call_id: &str,
    events: Vec<TurnEvent>,
    park: &CallParker,
    parked: &mut Vec<PendingInterrupt>,
    out: &mut dyn EventSink,
) -> PolicyResult {
    let mut pending_seen = false;
    for event in events {
        if event.kind == EventType::ToolCallPending && !pending_seen {
            parked.push(park(cx, engine, call_id, Some(&event))?);
            await_port(cx, engine.persist_snapshot(cx)).await?;
            pending_seen = true;
        }
        out.emit(event).await?;
    }
    if !pending_seen {
        parked.push(park(cx, engine, call_id, None)?);
        await_port(cx, engine.persist_snapshot(cx)).await?;
    }
    Ok(())
}
