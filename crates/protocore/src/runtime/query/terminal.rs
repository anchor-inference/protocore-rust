// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query.py @ 5e0f073: how a turn ends.
//!
//! The turn's loop (`super::stream_one_assistant_message`) asks here
//! whether the request is a forced terminal one (`_forced_terminal.
//! request_mode`, `query.py:3800`, `:3841`), what such a request admits
//! (`_drop_calls_a_forced_turn_does_not_admit`, `:9738`), and whether a
//! terminal tool result closes the run or earns one corrective turn first
//! (`_finalise_or_verify_first`, `:1078`). The primitives of the core's turn
//! policies that are the end of a run - the wind-down (`_enter_soft_stop`,
//! `_soft_stop_turn_budget`), the finish on a preserved answer - are made
//! here, one factory each. What is not built is [`TurnError::Unbuilt`] or an
//! `UnbuiltError` raised through the policy.

use std::sync::Arc;

use crate::contracts::turn_policy::TurnFlagsCell;
use crate::contracts::types::ToolCall;
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::query_engine::{QueryEngine, TurnError, unbuilt_port_error};
use crate::runtime::turn_policies::provider_failure::PreservedAnswerFinish;
use crate::runtime::turn_policies::run_ceilings::{WindDownBudget, WindDownEntry};
use crate::runtime::turn_policies::{PolicyStop, RunPredicate};

const AREA: &str = "terminal";

fn not_built(what: &str) -> PortError {
    unbuilt_port_error(AREA, what)
}

/// `_forced_terminal.request_mode(engine) is not None` (`query.py:3800`,
/// `:3841`): whether the request about to be (or just) streamed is a forced
/// terminal one. Nothing arms a forced terminal call until the area builds
/// it, so no request is one.
pub fn forcing_this_request(_engine: &QueryEngine) -> Result<bool, TurnError> {
    Ok(false)
}

/// `_drop_calls_a_forced_turn_does_not_admit(engine, tool_calls)`
/// (`query.py:9738`).
pub fn drop_calls_a_forced_turn_does_not_admit(
    _engine: &QueryEngine,
    _tool_calls: Vec<ToolCall>,
) -> Result<Vec<ToolCall>, TurnError> {
    Err(TurnError::unbuilt(
        AREA,
        "_drop_calls_a_forced_turn_does_not_admit",
    ))
}

/// `_finalise_or_verify_first(engine, flags)` (`query.py:1078`): `true`
/// when a bounded corrective turn went in before the terminal result closes
/// the run; otherwise `flags.terminal_tool_completed` is set.
pub async fn finalise_or_verify_first(
    _engine: &QueryEngine,
    _cx: &mut CallCx,
    _flags: &TurnFlagsCell,
) -> Result<bool, TurnError> {
    Err(TurnError::unbuilt(
        AREA,
        "_finalise_or_verify_first (_maybe_inject_pre_terminal_self_verify)",
    ))
}

/// `if self.is_terminal: soft_stop.leave(self)` of `driving_turn`'s
/// `finally` (`query_engine.py:2140-2151`): a wind-down only this area
/// enters; nothing to leave while none can be armed.
pub fn soft_stop_leave(_engine: &QueryEngine) -> Result<(), TurnError> {
    Ok(())
}

/// `_soft_stop.finalize(engine)` of `_emit_voluntary_completion`
/// (`query.py:1047`): the `soft_stop_finalized` state change of a run that
/// finished during a wind-down; none while none can be armed.
pub fn soft_stop_finalize(_engine: &QueryEngine) -> Result<Option<TurnEvent>, PortError> {
    Ok(None)
}

/// `_enter_soft_stop(engine, ...)` (`query.py:346`) as `enter_wind_down`:
/// no events while the wind-down is switched off (the caller then takes its
/// own terminal), and not built when it is on.
pub fn enter_soft_stop(engine: &QueryEngine) -> WindDownEntry {
    let engine = engine.clone();
    Arc::new(move |_, _, _, _, _| {
        if !engine.rc().soft_stop_enabled {
            return Ok(Vec::new());
        }
        Err(not_built("_enter_soft_stop"))
    })
}

/// `_soft_stop_turn_budget` (`query.py:383`).
pub fn soft_stop_turn_budget(_engine: &QueryEngine) -> WindDownBudget {
    Arc::new(|_, _, _| Err(not_built("_soft_stop_turn_budget")))
}

/// `_complete_run_on_preserved_answer` (`query.py:8522`).
pub fn complete_run_on_preserved_answer(_engine: &QueryEngine) -> PreservedAnswerFinish {
    Arc::new(|_, _, _, _| {
        Box::pin(async {
            Err(PolicyStop::Port(not_built(
                "_complete_run_on_preserved_answer",
            )))
        })
    })
}

/// `_forced_terminal.request_mode(engine) is not None` as the policies'
/// `forcing_terminal_call` predicate.
pub fn forcing_terminal_call(engine: &QueryEngine) -> RunPredicate {
    let engine = engine.clone();
    Arc::new(move |_, _| forcing_this_request(&engine).map_err(|e| not_built(&e.to_string())))
}

/// `_has_visible_assistant_prose_after_work` (`query.py:8422`), reached by
/// `_preserve_completed_answer_on_stream_error` once a round answered.
pub fn has_visible_assistant_prose_after_work(_engine: &QueryEngine) -> Result<bool, PortError> {
    Err(not_built("_has_visible_assistant_prose_after_work"))
}
