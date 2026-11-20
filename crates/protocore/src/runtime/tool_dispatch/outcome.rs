// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The outcome types of one tool dispatch.
//!
//! Translation of the outcome types of protocore/runtime/tool_dispatch.py
//! @ 5e0f073 (`DispatchErrorKind`, `DispatchOutcome`). Every kind wraps into a failed
//! `tool_result` block; the model sees the failure and recovers on its next
//! turn. `consecutive_error_cap` is the kind a real failure is rewritten to
//! once the run's streak of identical errors passes
//! `LoopConstants.tool_dispatch_consecutive_error_cap`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::contracts::evidence::{EvidenceProducerBinding, EvidenceRecord};
use crate::contracts::types::{ToolCall, ToolResultImage};

/// Why a dispatch failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DispatchErrorKind {
    /// The arguments were refused.
    Validation,
    /// The permission gate refused the call.
    Permission,
    /// The tool failed.
    Execution,
    /// The tool timed out.
    Timeout,
    /// The tool was rate-limited.
    RateLimit,
    /// No tool of that name.
    UnknownTool,
    /// The tool's circuit breaker is open.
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

    /// The kind named `value`, if it is one.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl std::fmt::Display for DispatchErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Final outcome of one dispatch: what the caller appends to history as the
/// call's result, and whether the loop must wait instead.
///
/// `success` is true only when the tool ran and returned a non-error result;
/// `is_error` mirrors its negation. `approval_required` / `ask_user_required`
/// mean the loop waits and appends no result. `canonical_content` is the
/// whole value when `content` is a projection of it (`None`: the same
/// value); a `post_tool_use` hook that rewrote the output leaves it,
/// `canonical_ref` and `ui_payload` unset. `replay_message` is the failure
/// text as written before such a hook rewrote it: it lives on this value
/// only, and two outcomes that differ only there are equal.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DispatchOutcome {
    /// The call.
    pub tool_call: ToolCall,
    /// Whether the tool succeeded.
    pub success: bool,
    /// What goes into the transcript as the result.
    pub content: String,
    /// Whether the result is an error.
    pub is_error: bool,
    /// Why the dispatch failed, when it did.
    pub error_kind: Option<DispatchErrorKind>,
    /// Whether the call waits for approval.
    pub approval_required: bool,
    /// The token an approver quotes.
    pub approval_token: Option<String>,
    /// Whether the call waits for the user's answer.
    pub ask_user_required: bool,
    /// The question, for the host to show.
    pub ask_user_payload: Option<Map<String, Value>>,
    /// Whether the tool raised `ExternalCallPauseRequested`: the call was
    /// handed to an executor outside the run that went away. The loop
    /// parks it as an `external_call` interrupt and appends no result; the
    /// host hands the call over again when the executor is back.
    pub external_call_required: bool,
    /// What the tool said about where the call went, verbatim.
    pub external_call_payload: Option<Map<String, Value>>,
    /// How long the call took, in milliseconds.
    pub duration_ms: i64,
    /// What the tool and the dispatcher note on the result.
    pub metadata: Option<Map<String, Value>>,
    /// The evidence the call produced.
    pub evidence_records: Vec<EvidenceRecord>,
    /// The trusted producer of that evidence.
    pub evidence_producer: Option<EvidenceProducerBinding>,
    /// The full result, when `content` is shortened.
    pub canonical_content: Option<String>,
    /// What a host shows of the result.
    pub ui_payload: Option<Map<String, Value>>,
    /// Where the full result is stored.
    pub canonical_ref: Option<String>,
    /// The path the call wrote, when it wrote one.
    pub path: Option<String>,
    /// The images the result carries.
    pub images: Vec<ToolResultImage>,
    /// The message a replay of the call puts in place of running it.
    pub replay_message: Option<String>,
}

impl DispatchOutcome {
    /// An outcome with the four required fields and every other at the
    /// reference's default.
    pub fn new(
        tool_call: ToolCall,
        success: bool,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            tool_call,
            success,
            content: content.into(),
            is_error,
            error_kind: None,
            approval_required: false,
            approval_token: None,
            ask_user_required: false,
            ask_user_payload: None,
            external_call_required: false,
            external_call_payload: None,
            duration_ms: 0,
            metadata: None,
            evidence_records: Vec::new(),
            evidence_producer: None,
            canonical_content: None,
            ui_payload: None,
            canonical_ref: None,
            path: None,
            images: Vec::new(),
            replay_message: None,
        }
    }
}

impl PartialEq for DispatchOutcome {
    /// Every field but `replay_message` (`compare=False` in the reference).
    fn eq(&self, other: &Self) -> bool {
        self.tool_call == other.tool_call
            && self.success == other.success
            && self.content == other.content
            && self.is_error == other.is_error
            && self.error_kind == other.error_kind
            && self.approval_required == other.approval_required
            && self.approval_token == other.approval_token
            && self.ask_user_required == other.ask_user_required
            && self.ask_user_payload == other.ask_user_payload
            && self.external_call_required == other.external_call_required
            && self.external_call_payload == other.external_call_payload
            && self.duration_ms == other.duration_ms
            && self.metadata == other.metadata
            && self.evidence_records == other.evidence_records
            && self.evidence_producer == other.evidence_producer
            && self.canonical_content == other.canonical_content
            && self.ui_payload == other.ui_payload
            && self.canonical_ref == other.canonical_ref
            && self.path == other.path
            && self.images == other.images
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

    #[test]
    fn outcomes_compare_without_the_replay_message() {
        let call = ToolCall::new("Read", Map::new());
        let mut a = DispatchOutcome::new(call.clone(), false, "boom", true);
        a.error_kind = Some(DispatchErrorKind::Execution);
        let mut b = a.clone();
        b.replay_message = Some("unmasked".into());
        assert_eq!(a, b);
        b.duration_ms = 3;
        assert_ne!(a, b);
        let fresh = DispatchOutcome::new(call, true, "ok", false);
        assert!(fresh.evidence_records.is_empty() && fresh.images.is_empty());
        assert_eq!(fresh.duration_ms, 0);
    }
}
