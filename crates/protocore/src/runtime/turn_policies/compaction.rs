// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/turn_policies/compaction.py @ 0e80b0c.
//!
//! Compaction between the tool results and the next stream.
//!
//! The results of the batch just dispatched are in history, and the next
//! assistant stream is about to be built from all of it. Without a check here
//! the turn rebuilds its payload from the full transcript every iteration and
//! grows until an upstream context-length error stops it - a failure that
//! arrives as a provider error and reads as one, long after the growth that
//! caused it.
//!
//! So the gate runs where the growth happens. It protects the batch that was
//! just produced: those results have not been read by the model yet, and a
//! window that only keeps the trailing few messages would summarise the
//! fifth-from-last of a wide parallel batch in the same iteration that produced
//! it.
//!
//! A pass here is proactive: nothing has been rejected yet. A pass with nothing
//! to do is not opened, and one that exhausts the retry budget suspends the
//! summariser tiers for a bounded stretch instead of ending the run - the
//! request goes out, Tier 1 keeps running, and a real rejection is recovered by
//! the reactive path.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use super::{EventSink, NativeTurnPolicy, PolicyResult, PolicyStop, RunFn};
use crate::contracts::turn_policy::{TurnContext, TurnCoordinate};
use crate::exec::emitter::Closed;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::policy::TurnState;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use futures::future::BoxFuture as Fut;

/// How one compaction pass is asked for (`Compactor(engine, force=...,
/// reason=..., protect_tail_from_index=...)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompactRequest<'r> {
    /// Whether the pass runs whatever the trigger says.
    pub force: bool,
    /// Why it is asked for.
    pub reason: &'r str,
    /// The index from which no message is touched.
    pub protect_tail_from_index: Option<i64>,
}

/// Run compaction over the run's history, forced or not, under a named reason
/// (`Compactor`); its events go to the sink.
pub type Compactor = Arc<
    dyn for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            CompactRequest<'a>,
            &'a mut dyn EventSink,
        ) -> Fut<'a, PolicyResult>
        + Send
        + Sync,
>;

/// A [`Compactor`] from a closure.
pub fn compactor<F>(f: F) -> Compactor
where
    F: for<'a> Fn(
            &'a CallCx,
            &'a dyn TurnState,
            CompactRequest<'a>,
            &'a mut dyn EventSink,
        ) -> Fut<'a, PolicyResult>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// Where the in-flight tool batch starts, so compaction leaves it alone
/// (`BatchProtectIndex`): `protect_index(engine.history)`, asked of the run
/// as it stands, so a host's index reads the host's history itself.
pub type BatchProtectIndex = RunFn<Option<i64>>;

/// The calibrated size of the run's prompt as it stands (`PromptTokens`).
pub type PromptTokens = RunFn<i64>;

/// Compact between a dispatched batch and the stream that will read it.
pub struct PerIterationCompactionPolicy {
    compact: Compactor,
    protect_index: BatchProtectIndex,
    prompt_tokens: PromptTokens,
}

impl PerIterationCompactionPolicy {
    /// The policy's name.
    pub const NAME: &'static str = "per_iteration_compaction";
    /// The coordinates it is consulted at.
    pub const COORDINATES: [TurnCoordinate; 1] = [TurnCoordinate::IterationEnd];

    /// The policy over the engine's compactor.
    pub fn new(
        compact: Compactor,
        protect_index: BatchProtectIndex,
        prompt_tokens: PromptTokens,
    ) -> Self {
        Self {
            compact,
            protect_index,
            prompt_tokens,
        }
    }
}

/// `int(payload.get(key) or 0)`.
fn payload_tokens(payload: &Map<String, Value>, key: &str) -> Result<i64, PortError> {
    let value = payload.get(key).cloned().unwrap_or(Value::Null);
    let falsy = match &value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n == 0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    };
    if falsy {
        return Ok(0);
    }
    crate::runtime::usage::py_int(&value).map_err(|error| {
        let class = match &error {
            crate::runtime::usage::UsageDictError::ValueError(_) => "builtins.ValueError",
            crate::runtime::usage::UsageDictError::TypeError(_) => "builtins.TypeError",
        };
        PortError::exception(
            [class, "builtins.Exception", "builtins.BaseException"],
            error.to_string(),
        )
    })
}

/// A sink that forwards to another and reads the tokens off the
/// `COMPACTION_COMPLETED` event that goes by.
struct Watching<'s> {
    inner: &'s mut dyn EventSink,
    before: i64,
    after: i64,
    failure: Option<PortError>,
}

impl EventSink for Watching<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        if event.kind == EventType::CompactionCompleted {
            match (
                payload_tokens(&event.payload, "tokens_before"),
                payload_tokens(&event.payload, "tokens_after"),
            ) {
                (Ok(before), Ok(after)) => {
                    self.before = before;
                    self.after = after;
                }
                (Err(error), _) | (_, Err(error)) => {
                    // `int()` raised in the reference, inside the loop, before
                    // the `yield`: the event is not forwarded and the pass
                    // ends with the exception.
                    self.failure = Some(error);
                    return Box::pin(std::future::ready(Err(Closed)));
                }
            }
        }
        self.inner.emit(event)
    }
}

impl NativeTurnPolicy for PerIterationCompactionPolicy {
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
            let rc = engine.rc(cx)?;
            if !rc.compaction_per_iteration_enabled {
                return Ok(());
            }
            let emergency = rc.compaction_emergency_proactive_enabled
                && engine.needs_emergency_compaction(cx)?;
            if !emergency && engine.compaction_backoff_left(cx)? > 0 {
                let grown_past = engine.compaction_backoff_prompt_tokens(cx)? as f64
                    * (1.0 + rc.compaction_no_gain_backoff_growth_ratio);
                if (self.prompt_tokens)(cx, engine)? as f64 >= grown_past {
                    // The gain reading the backoff rests on describes a history
                    // that is no longer there: new content arrived, and it may
                    // be exactly what the pass can shed.
                    engine.set_compaction_backoff_left(cx, 0)?;
                } else {
                    // The last routine pass changed nothing the next one could
                    // improve on; paying for it every iteration is the crawl
                    // the backoff exists to stop.
                    let left = engine.compaction_backoff_left(cx)?;
                    engine.set_compaction_backoff_left(cx, left - 1)?;
                    return Ok(());
                }
            }
            if !emergency && !engine.needs_compaction(cx)? {
                return Ok(());
            }
            let reason = if emergency {
                "proactive_per_iteration_emergency"
            } else {
                "proactive_per_iteration"
            };
            let protect_tail_from_index = (self.protect_index)(cx, engine)?;
            let mut watching = Watching {
                inner: out,
                before: 0,
                after: 0,
                failure: None,
            };
            let ran = (self.compact)(
                cx,
                engine,
                CompactRequest {
                    force: emergency,
                    reason,
                    protect_tail_from_index,
                },
                &mut watching,
            )
            .await;
            if let Some(error) = watching.failure.take() {
                return Err(PolicyStop::Port(error));
            }
            ran?;
            let (before, after) = (watching.before, watching.after);
            if !emergency
                && before > 0
                && ((before - after) as f64) < rc.compaction_min_gain_ratio * before as f64
            {
                engine.set_compaction_backoff_left(cx, rc.compaction_no_gain_backoff_iterations)?;
                engine.set_compaction_backoff_prompt_tokens(cx, after)?;
            }
            Ok(())
        })
    }
}
