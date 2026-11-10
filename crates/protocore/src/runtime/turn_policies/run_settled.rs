// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_maybe_run_settled_event` (`runtime/query.py:1230` @ 5e0f073): the event
//! that says a run has settled, emitted once per run.
//!
//! The decision and the payload are here; what the engine holds - the latch,
//! the state, the history and the tool-call ledger - is [`SettledHost`].

use serde_json::{Map, Value, json};

use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::loop_state::LoopState;

/// What `_maybe_run_settled_event` reads of the engine and writes to it.
pub trait SettledHost {
    /// `engine.config.rc.run_settled_enabled`.
    fn run_settled_enabled(&self) -> bool;
    /// `engine._run_settled_emitted`.
    fn run_settled_emitted(&self) -> bool;
    /// `engine._run_settled_emitted = True`.
    fn latch_run_settled(&self);
    /// `engine.state`.
    fn state(&self) -> LoopState;
    /// `engine.config.run_id`.
    fn run_id(&self) -> String;
    /// `engine.turn_id()`.
    fn turn_id(&self) -> String;
    /// `engine.has_final_answer`.
    fn has_final_answer(&self) -> bool;
    /// `engine.tool_call_ledger` (a copy of every entry).
    fn tool_call_ledger(&self) -> Vec<Map<String, Value>>;
    /// `engine.tool_call_ledger_truncated`.
    fn tool_call_ledger_truncated(&self) -> bool;
}

/// `_maybe_run_settled_event`: `None` while the switch is off, once the event
/// has been emitted, and during a compaction (query.py:1231-1236); otherwise
/// the latch is set and the event is built.
pub fn maybe_run_settled_event(host: &dyn SettledHost) -> Option<TurnEvent> {
    if !host.run_settled_enabled() || host.run_settled_emitted() {
        return None;
    }
    if host.state() == LoopState::Compacting {
        return None;
    }
    host.latch_run_settled();
    let ledger: Vec<Value> = host
        .tool_call_ledger()
        .into_iter()
        .map(Value::Object)
        .collect();
    let payload = json!({
        "turn_id": host.turn_id(),
        "phase_was": host.state().as_str(),
        "will_continue": false,
        // The two facts about the run that neither `status` nor `stop_reason`
        // carries: was the user answered, and what did the run actually call.
        "has_final_answer": host.has_final_answer(),
        "tool_calls": ledger,
        "tool_calls_truncated": host.tool_call_ledger_truncated(),
    });
    let Value::Object(payload) = payload else {
        unreachable!("a json! object literal is an object")
    };
    Some(TurnEvent::new(
        EventType::RunSettled,
        host.run_id(),
        payload,
    ))
}
