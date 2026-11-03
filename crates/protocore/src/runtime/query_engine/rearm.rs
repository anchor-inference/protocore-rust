// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073: what a turn
//! must not inherit — `_reset_per_turn_state` (`:1904-1970`) and the
//! forcing a continuation carries across it (`run`, `:2048-2071`).
//!
//! `rearm()` (`:2595`) rebuilds every attribute not in
//! `_REARM_PRESERVED_ATTRS`; the skeleton's share of it is
//! [`rearm_state`], and each module that keeps state in an
//! [`crate::ports::engine_view::EngineSlots`] slot is cleared with the slots.

use super::state::EngineState;

/// The counters and latches `_reset_per_turn_state` puts back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PerTurnState {
    /// `_tool_call_truncated_recovery_count`.
    pub tool_call_truncated_recovery_count: i64,
    /// `_post_tool_empty_nudge_count`.
    pub post_tool_empty_nudge_count: i64,
    /// `_empty_completion_redrive_count`.
    pub empty_completion_redrive_count: i64,
    /// `_terminal_call_forced`.
    pub terminal_call_forced: bool,
    /// `_terminal_call_forced_attempts`.
    pub terminal_call_forced_attempts: i64,
    /// `_terminal_call_forced_mode`.
    pub terminal_call_forced_mode: Option<String>,
    /// `_transient_stream_retry_count`.
    pub transient_stream_retry_count: i64,
}

/// The forcing a continuation run carries (`carried_forcing`, `:2048-2058`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CarriedForcing {
    pub forced: bool,
    pub attempts: i64,
    pub mode: Option<String>,
}

/// `_reset_per_turn_state()` (`query_engine.py:1904`). Idempotent.
pub fn reset_per_turn_state(state: &mut EngineState) {
    state.per_turn.tool_call_truncated_recovery_count = 0;
    state.per_turn.post_tool_empty_nudge_count = 0;
    state.per_turn.empty_completion_redrive_count = 0;
    state.terminal_only_active = false;
    state.per_turn.terminal_call_forced = false;
    state.per_turn.terminal_call_forced_attempts = 0;
    state.per_turn.terminal_call_forced_mode = None;
    state.per_turn.transient_stream_retry_count = 0;
}

/// The forcing of the turn being continued (`initial_message is None`).
pub fn take_forcing(state: &EngineState) -> CarriedForcing {
    CarriedForcing {
        forced: state.per_turn.terminal_call_forced,
        attempts: state.per_turn.terminal_call_forced_attempts,
        mode: state.per_turn.terminal_call_forced_mode.clone(),
    }
}

/// Put a carried forcing back after the reset (`:2059-2071`): the latch
/// that goes with a forcing goes with it.
pub fn restore_forcing(state: &mut EngineState, carried: CarriedForcing) {
    state.per_turn.terminal_call_forced = carried.forced;
    state.per_turn.terminal_call_forced_attempts = carried.attempts;
    state.per_turn.terminal_call_forced_mode = carried.mode;
    if state.per_turn.terminal_call_forced {
        state.terminal_only_active = true;
    }
}

/// The skeleton's share of `rearm()` (`:2595-2696`): every field of
/// [`EngineState`] goes back to its constructor value — `state` included
/// (PENDING), the turn count, the usage, the run clock — except those
/// `_REARM_PRESERVED_ATTRS` (`:940-1060`) names: `history`, and among the
/// fields here `_restored_model_change` and `_live_model_name`. The caller
/// checks `is_terminal` first (`InvalidStateTransitionError` otherwise) and
/// clears the engine's slots and the stop flag.
pub fn rearm_state(state: &mut EngineState) {
    let fresh = EngineState {
        history: state.history.clone(),
        restored_model_change: state.restored_model_change.take(),
        live_model_name: state.live_model_name.take(),
        ..EngineState::default()
    };
    *state = fresh;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_continuation_keeps_its_forcing_and_its_latch() {
        let mut s = EngineState::default();
        s.per_turn.terminal_call_forced = true;
        s.per_turn.terminal_call_forced_attempts = 2;
        s.per_turn.transient_stream_retry_count = 3;
        let carried = take_forcing(&s);
        reset_per_turn_state(&mut s);
        assert_eq!(s.per_turn, PerTurnState::default());
        assert!(!s.terminal_only_active);
        restore_forcing(&mut s, carried);
        assert!(s.per_turn.terminal_call_forced);
        assert_eq!(s.per_turn.terminal_call_forced_attempts, 2);
        assert!(s.terminal_only_active);
        assert_eq!(s.per_turn.transient_stream_retry_count, 0);
    }
}
