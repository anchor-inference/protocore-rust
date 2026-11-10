// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: the tool round.
//!
//! The turn's loop (`super::stream_one_assistant_message`) hands the calls
//! of an assistant message to [`dispatch_tool_calls`] - the inline block of
//! `_stream_one_assistant_message` from the per-message cap to the end of
//! the batching walk (`query.py:4151-4797`) - and reads back what the
//! round left: the calls a gate parked, and whether a corrective turn went
//! in. The turn's start replays the outcomes the store recorded
//! (`_replay_recorded_tool_outcomes`, `:11349`), settles the intents a run
//! left open (`_settle_interrupted_tool_intents`, `:11197`) and forgets the
//! answered ones (`_discard_answered_tool_outcomes`, `:11433`). What is not
//! built is [`TurnError::Unbuilt`].

use crate::contracts::interrupt::PendingInterrupt;
use crate::contracts::turn_policy::TurnFlagsCell;
use crate::contracts::types::ToolCall;
use crate::ports::drive::CallCx;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::query_engine::{QueryEngine, TurnError};
use crate::runtime::turn_policies::TurnPolicyRegistry;

const AREA: &str = "dispatch";

/// What one tool round left for the loop.
#[derive(Clone, Debug, Default)]
pub struct DispatchRound {
    /// `parked_calls`: every call of the message a gate held, in the order
    /// the model asked for them.
    pub parked_calls: Vec<PendingInterrupt>,
    /// `self_verify_injected`: a corrective turn went in and the walk
    /// stopped without finalising.
    pub self_verify_injected: bool,
}

/// The tool round of `_stream_one_assistant_message` (`query.py:4151-4797`):
/// the per-message cap, the calls held for rules, the hook predicate and
/// its cancel checkpoint, the parallel and delegation partitions, and the
/// walk over `pending_tool_calls` in batches. Every result lands in the
/// history; `max_messages` grows by the corrective turns it grants.
pub async fn dispatch_tool_calls(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _flags: &TurnFlagsCell,
    _policies: &TurnPolicyRegistry,
    _pending_tool_calls: &[ToolCall],
    _max_messages: &mut i64,
) -> Result<DispatchRound, TurnError> {
    Err(TurnError::unbuilt(
        AREA,
        "the tool round of _stream_one_assistant_message",
    ))
}

/// `_interrupt_parked_event(engine, parked_calls[0])` (`query.py:11018`):
/// the one announcement of a message whose calls a gate held.
pub fn interrupt_parked_event(
    _engine: &QueryEngine,
    _parked: &PendingInterrupt,
) -> Result<TurnEvent, TurnError> {
    Err(TurnError::unbuilt(AREA, "_interrupt_parked_event"))
}

/// `_replay_recorded_tool_outcomes(engine)` (`query.py:11349`): nothing to
/// replay without a tool outcome store.
pub async fn replay_recorded_tool_outcomes(
    _engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    if cx.ports().tool_outcome_store.is_none() {
        return Ok(());
    }
    Err(TurnError::unbuilt(
        AREA,
        "_replay_recorded_tool_outcomes with a tool outcome store",
    ))
}

/// `_discard_answered_tool_outcomes(engine)` (`query.py:11433`): nothing
/// to discard without a tool outcome store.
pub async fn discard_answered_tool_outcomes(
    _engine: &QueryEngine,
    cx: &mut CallCx,
) -> Result<(), TurnError> {
    if cx.ports().tool_outcome_store.is_none() {
        return Ok(());
    }
    Err(TurnError::unbuilt(
        AREA,
        "_discard_answered_tool_outcomes with a tool outcome store",
    ))
}

/// `if engine.open_intents: async for evt in
/// _settle_interrupted_tool_intents(engine)` (`query.py:2454`,
/// `:11197`). The native state carries no open intents until the area
/// builds them, so a run never has one to settle.
pub async fn settle_interrupted_tool_intents(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
) -> Result<(), TurnError> {
    Ok(())
}
