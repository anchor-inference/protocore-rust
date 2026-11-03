// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The outcome types of one tool dispatch.
//!
//! Translation of the error taxonomy of protocore/runtime/tool_dispatch.py
//! @ 5e0f073 (`DispatchErrorKind`). Every kind wraps into a failed
//! `tool_result` block; the model sees the failure and recovers on its next
//! turn. `consecutive_error_cap` is the kind a real failure is rewritten to
//! once the run's streak of identical errors passes
//! `LoopConstants.tool_dispatch_consecutive_error_cap`.
//!
//! `DispatchOutcome` holds a `ToolCall`, evidence records and result images
//! of the core contracts, and lands here with them.

use serde::{Deserialize, Serialize};

/// Why a dispatch failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchErrorKind {
    Validation,
    Permission,
    Execution,
    Timeout,
    RateLimit,
    UnknownTool,
    ConsecutiveErrorCap,
}

impl DispatchErrorKind {
    /// Every kind, in the reference's order.
    pub const ALL: [Self; 7] = [
        Self::Validation,
        Self::Permission,
        Self::Execution,
        Self::Timeout,
        Self::RateLimit,
        Self::UnknownTool,
        Self::ConsecutiveErrorCap,
    ];

    /// Wire value (also the member name of the reference's `StrEnum`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::Permission => "permission",
            Self::Execution => "execution",
            Self::Timeout => "timeout",
            Self::RateLimit => "rate_limit",
            Self::UnknownTool => "unknown_tool",
            Self::ConsecutiveErrorCap => "consecutive_error_cap",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl std::fmt::Display for DispatchErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_as_the_reference_spells_them() {
        for kind in DispatchErrorKind::ALL {
            assert_eq!(DispatchErrorKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::from(kind.as_str())
            );
        }
        assert_eq!(DispatchErrorKind::ALL.len(), 7);
    }
}
