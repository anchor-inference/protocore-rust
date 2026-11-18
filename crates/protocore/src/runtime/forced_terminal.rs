// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/forced_terminal.py @ 5e0f073.
//!
//! The terminal call a run owes once its answer is delivered. From the moment
//! the answer is delivered every request the run makes is constrained to a
//! tool call, in one of two modes chosen before the request opens:
//! [`MODE_TERMINAL`] names the terminal tool, [`MODE_ANY_TOOL`] requires any
//! call (after a refusal that says work is missing). The forcing is bounded
//! by `terminal_tool_forced_max_attempts`.
//!
//! This module holds only the state - whether the call is forced, the mode of
//! the request about to open, and how much of the budget is spent. On the pin
//! it lives on the engine as `_terminal_call_forced`,
//! `_terminal_call_forced_mode` and `_terminal_call_forced_attempts`; here it
//! is the engine state's [`PerTurnState`] fields of the same names, which
//! `_reset_per_turn_state` puts back. The functions come in two forms: over
//! the state itself (for the turn, under its own state lock) and over the
//! engine (for the binding and for code holding no lock).

use crate::contracts::runtime_constants::LoopConstants;
use crate::runtime::query_engine::QueryEngine;
use crate::runtime::query_engine::rearm::PerTurnState;

pub use crate::runtime::turn_policies::terminal_nudge::{
    MODE_ANY_TOOL, MODE_TERMINAL, REASON_EXHAUSTED, REASON_FORCED, REASON_RETRY, REASON_UNAVAILABLE,
};

/// Logger of the module (`get_logger(__name__)`).
pub const LOGGER: &str = "protocore.runtime.forced_terminal";

/// `MODES` (`forced_terminal.py:67`).
pub const MODES: [&str; 2] = [MODE_TERMINAL, MODE_ANY_TOOL];

/// `REASON_RELEASED` (`:81`): the forcing is lifted so the model can act.
pub const REASON_RELEASED: &str = "terminal_tool_forced_released";

/// `ValueError` of [`set_request_mode`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown forced terminal mode: {0}")]
#[non_exhaustive]
pub struct UnknownMode(pub String);

/// Whether `mode` is one of [`MODES`].
pub fn is_mode(mode: &str) -> bool {
    MODES.contains(&mode)
}

/// `is_armed(engine)` (`:84`).
pub fn is_armed_in(state: &PerTurnState) -> bool {
    state.terminal_call_forced
}

/// `request_mode(engine)` (`:93`): the mode of the forced request about to
/// open; `None` while the forcing is off or the stored mode is not a mode.
pub fn request_mode_in(state: &PerTurnState) -> Option<&str> {
    if !is_armed_in(state) {
        return None;
    }
    state
        .terminal_call_forced_mode
        .as_deref()
        .filter(|mode| is_mode(mode))
}

/// `set_request_mode(engine, mode)` (`:105`).
pub fn set_request_mode_in(
    state: &mut PerTurnState,
    mode: Option<&str>,
) -> Result<(), UnknownMode> {
    if let Some(mode) = mode
        && !is_mode(mode)
    {
        return Err(UnknownMode(format!("{mode:?}").replace('"', "'")));
    }
    state.terminal_call_forced_mode = mode.map(str::to_string);
    Ok(())
}

/// `arm(engine)` (`:111`): start forcing; `true` if it was not already.
pub fn arm_in(state: &mut PerTurnState) -> bool {
    if is_armed_in(state) {
        return false;
    }
    state.terminal_call_forced = true;
    state.terminal_call_forced_mode = None;
    true
}

/// `release(engine, *, reason)` (`:120`): stop forcing; the spent attempts
/// are not given back. Returns whether it was armed (the caller logs).
pub fn release_in(state: &mut PerTurnState) -> bool {
    if !is_armed_in(state) {
        return false;
    }
    state.terminal_call_forced = false;
    state.terminal_call_forced_mode = None;
    true
}

/// `attempts_spent(engine)` (`:134`).
pub fn attempts_spent_in(state: &PerTurnState) -> i64 {
    state.terminal_call_forced_attempts
}

/// `exhausted(engine)` (`:138`).
pub fn exhausted_in(state: &PerTurnState, rc: &LoopConstants) -> bool {
    attempts_spent_in(state) >= rc.terminal_tool_forced_max_attempts
}

/// `charge_attempt(engine)` (`:143`): spend one attempt, return which.
pub fn charge_attempt_in(state: &mut PerTurnState) -> i64 {
    state.terminal_call_forced_attempts = attempts_spent_in(state) + 1;
    state.terminal_call_forced_attempts
}

/// `spend_all(engine)` (`:149`).
pub fn spend_all_in(state: &mut PerTurnState, rc: &LoopConstants) {
    state.terminal_call_forced_attempts = rc.terminal_tool_forced_max_attempts;
}

/// The `DIAG forced_terminal.released` record of `release` (`:125`).
pub fn log_released(run_id: &str, reason: &str, attempts: i64) {
    tracing::warn!(
        target: LOGGER,
        "DIAG forced_terminal.released run={} reason={} attempts={}",
        run_id,
        reason,
        attempts,
    );
}

// ---- over the engine --------------------------------------------------------

/// `is_armed(engine)`.
pub fn is_armed(engine: &QueryEngine) -> bool {
    engine.with_state_host(|s| is_armed_in(&s.per_turn))
}

/// `request_mode(engine)`.
pub fn request_mode(engine: &QueryEngine) -> Option<String> {
    engine.with_state_host(|s| request_mode_in(&s.per_turn).map(str::to_string))
}

/// `set_request_mode(engine, mode)`.
pub fn set_request_mode(engine: &QueryEngine, mode: Option<&str>) -> Result<(), UnknownMode> {
    engine.with_state_host(|s| set_request_mode_in(&mut s.per_turn, mode))
}

/// `arm(engine)`.
pub fn arm(engine: &QueryEngine) -> bool {
    engine.with_state_host(|s| arm_in(&mut s.per_turn))
}

/// `release(engine, *, reason)`.
pub fn release(engine: &QueryEngine, reason: &str) {
    let released = engine
        .with_state_host(|s| release_in(&mut s.per_turn).then(|| attempts_spent_in(&s.per_turn)));
    if let Some(attempts) = released {
        log_released(&engine.config().run_id, reason, attempts);
    }
}

/// `attempts_spent(engine)`.
pub fn attempts_spent(engine: &QueryEngine) -> i64 {
    engine.with_state_host(|s| attempts_spent_in(&s.per_turn))
}

/// `exhausted(engine)`.
pub fn exhausted(engine: &QueryEngine) -> bool {
    let rc = engine.rc();
    engine.with_state_host(|s| exhausted_in(&s.per_turn, &rc))
}

/// `charge_attempt(engine)`.
pub fn charge_attempt(engine: &QueryEngine) -> i64 {
    engine.with_state_host(|s| charge_attempt_in(&mut s.per_turn))
}

/// `spend_all(engine)`.
pub fn spend_all(engine: &QueryEngine) {
    let rc = engine.rc();
    engine.with_state_host(|s| spend_all_in(&mut s.per_turn, &rc));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arm_release_and_modes() {
        let mut s = PerTurnState::default();
        assert!(arm_in(&mut s));
        assert!(!arm_in(&mut s));
        assert_eq!(request_mode_in(&s), None);
        set_request_mode_in(&mut s, Some(MODE_ANY_TOOL)).unwrap();
        assert_eq!(request_mode_in(&s), Some(MODE_ANY_TOOL));
        assert_eq!(
            set_request_mode_in(&mut s, Some("bogus"))
                .unwrap_err()
                .to_string(),
            "unknown forced terminal mode: 'bogus'"
        );
        // A stored value that is not a mode reads as none.
        s.terminal_call_forced_mode = Some("bogus".into());
        assert_eq!(request_mode_in(&s), None);
        assert_eq!(charge_attempt_in(&mut s), 1);
        assert!(release_in(&mut s));
        assert!(!release_in(&mut s));
        assert_eq!(s.terminal_call_forced_mode, None);
        assert_eq!(attempts_spent_in(&s), 1, "a release gives no attempt back");
    }

    #[test]
    fn exhaustion_follows_the_bound() {
        let rc = LoopConstants::default();
        let mut s = PerTurnState::default();
        assert!(!exhausted_in(&s, &rc));
        spend_all_in(&mut s, &rc);
        assert!(exhausted_in(&s, &rc));
        assert_eq!(attempts_spent_in(&s), rc.terminal_tool_forced_max_attempts);
    }
}
