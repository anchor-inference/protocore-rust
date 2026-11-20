// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `LoopState` — the query engine's in-flight phase.
//!
//! Distinct from `RunStatus` (the persistent row mirror) and `RunState` (the
//! hot record): a `LoopState` transitions several times per persistent run.
//!
//! Legal transitions live in one table and [`assert_transition`] is the only
//! way through it. `AWAITING` is the one phase that means nothing on its
//! own: [`assert_awaiting_is_witnessed`] refuses it when no wait is recorded
//! beside it, at the transition, where the caller that skipped the record is
//! still on the stack.
//!
//! Translation of protocore/runtime/loop_state.py @ 0e80b0c.

use serde::{Deserialize, Serialize};

/// In-flight query-engine phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LoopState {
    /// Admitted, not started.
    Pending,
    /// Running.
    Running,
    /// Waiting for the host (an approval, an answer).
    Awaiting,
    /// Compacting its history.
    Compacting,
    /// Finished normally.
    Completed,
    /// Finished with a failure.
    Failed,
    /// Stopped by a cancellation.
    Cancelled,
}

impl LoopState {
    /// Every phase, in declaration order.
    pub const ALL: [Self; 7] = [
        Self::Pending,
        Self::Running,
        Self::Awaiting,
        Self::Compacting,
        Self::Completed,
        Self::Failed,
        Self::Cancelled,
    ];

    /// Wire value, as the upstream `StrEnum` spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Awaiting => "awaiting",
            Self::Compacting => "compacting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Upstream member name, for a host that reads `.name` rather than `.value`.
    pub fn member_name(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Running => "RUNNING",
            Self::Awaiting => "AWAITING",
            Self::Compacting => "COMPACTING",
            Self::Completed => "COMPLETED",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
        }
    }

    /// Resolve a wire value.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value)
    }
}

/// Terminal phases — no further transitions allowed.
pub const TERMINAL_STATES: [LoopState; 3] = [
    LoopState::Completed,
    LoopState::Failed,
    LoopState::Cancelled,
];

/// Legal outgoing edges for one phase. Terminal phases have none.
fn valid_transitions(from_state: LoopState) -> &'static [LoopState] {
    match from_state {
        LoopState::Pending => &[
            LoopState::Running,
            // cancel before start
            LoopState::Cancelled,
            // init failure
            LoopState::Failed,
        ],
        LoopState::Running => &[
            LoopState::Awaiting,
            LoopState::Compacting,
            LoopState::Completed,
            LoopState::Failed,
            LoopState::Cancelled,
        ],
        LoopState::Awaiting => &[LoopState::Running, LoopState::Cancelled, LoopState::Failed],
        LoopState::Compacting => &[LoopState::Running, LoopState::Failed, LoopState::Cancelled],
        LoopState::Completed | LoopState::Failed | LoopState::Cancelled => &[],
    }
}

/// A transition that is not in the legal table.
///
/// Carries the offending pair so a caller can report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidStateTransition {
    /// The state left.
    pub from_state: LoopState,
    /// The state asked for.
    pub to_state: LoopState,
}

impl std::fmt::Display for InvalidStateTransition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid LoopState transition: {} \u{2192} {}",
            self.from_state.as_str(),
            self.to_state.as_str()
        )
    }
}

impl std::error::Error for InvalidStateTransition {}

/// Fail unless the transition is in the legal table.
pub fn assert_transition(
    from_state: LoopState,
    to_state: LoopState,
) -> Result<(), InvalidStateTransition> {
    if valid_transitions(from_state).contains(&to_state) {
        Ok(())
    } else {
        Err(InvalidStateTransition {
            from_state,
            to_state,
        })
    }
}

/// `AWAITING` entered with nothing recorded that could end the wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnwitnessedAwait;

/// The reference's message for [`UnwitnessedAwait`], word for word.
pub const UNWITNESSED_AWAIT_MESSAGE: &str = "cannot enter AWAITING with no pending interrupt: the run would \
stop with nothing recorded that could resume it. Park the typed \
interrupt for the call being waited on first.";

impl std::fmt::Display for UnwitnessedAwait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(UNWITNESSED_AWAIT_MESSAGE)
    }
}

impl std::error::Error for UnwitnessedAwait {}

/// Refuse an `AWAITING` that names nothing it is waiting for.
///
/// `pending_interrupts` is how many open waits stand beside the state: any
/// number above zero is legal (a batch parked together is one `AWAITING`
/// carrying several interrupts); zero or less is not.
pub fn assert_awaiting_is_witnessed(
    to_state: LoopState,
    pending_interrupts: i64,
) -> Result<(), UnwitnessedAwait> {
    if to_state == LoopState::Awaiting && pending_interrupts <= 0 {
        return Err(UnwitnessedAwait);
    }
    Ok(())
}

/// The legal targets of `from_state`, in the reference's order.
pub fn legal_targets(from_state: LoopState) -> &'static [LoopState] {
    valid_transitions(from_state)
}

/// Whether `state` is a terminal phase.
pub fn is_terminal(state: LoopState) -> bool {
    TERMINAL_STATES.contains(&state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legal_transitions_pass() {
        for (from, to) in [
            (LoopState::Pending, LoopState::Running),
            (LoopState::Pending, LoopState::Cancelled),
            (LoopState::Running, LoopState::Awaiting),
            (LoopState::Running, LoopState::Compacting),
            (LoopState::Running, LoopState::Completed),
            (LoopState::Awaiting, LoopState::Running),
            (LoopState::Compacting, LoopState::Failed),
        ] {
            assert!(assert_transition(from, to).is_ok(), "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn illegal_transitions_carry_the_offending_pair() {
        let err = assert_transition(LoopState::Completed, LoopState::Running).unwrap_err();
        assert_eq!(err.from_state, LoopState::Completed);
        assert_eq!(err.to_state, LoopState::Running);
        assert!(err.to_string().contains("completed"));
        assert!(assert_transition(LoopState::Pending, LoopState::Compacting).is_err());
        assert!(assert_transition(LoopState::Awaiting, LoopState::Compacting).is_err());
    }

    #[test]
    fn terminal_phases_have_no_outgoing_edges() {
        for state in TERMINAL_STATES {
            assert!(is_terminal(state));
            assert!(valid_transitions(state).is_empty());
            for target in LoopState::ALL {
                assert!(assert_transition(state, target).is_err());
            }
        }
        for state in [
            LoopState::Pending,
            LoopState::Running,
            LoopState::Awaiting,
            LoopState::Compacting,
        ] {
            assert!(!is_terminal(state));
        }
    }

    #[test]
    fn awaiting_needs_a_recorded_wait() {
        assert_eq!(
            assert_awaiting_is_witnessed(LoopState::Awaiting, 0),
            Err(UnwitnessedAwait)
        );
        assert!(assert_awaiting_is_witnessed(LoopState::Awaiting, -1).is_err());
        assert!(assert_awaiting_is_witnessed(LoopState::Awaiting, 3).is_ok());
        assert!(assert_awaiting_is_witnessed(LoopState::Running, 0).is_ok());
        assert!(
            UnwitnessedAwait
                .to_string()
                .starts_with("cannot enter AWAITING with no pending interrupt: the run would stop")
        );
    }

    #[test]
    fn wire_values_round_trip() {
        for state in LoopState::ALL {
            assert_eq!(LoopState::parse(state.as_str()), Some(state));
        }
        assert_eq!(LoopState::parse("nope"), None);
    }
}
