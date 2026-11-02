// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Generic projection rules for verification-gated candidate delivery.
//!
//! This module deliberately operates on typed turn events and sealed candidate
//! contracts. It never inspects generated prose, URLs, citations, or tool
//! names. The service that owns a public event stream decides when to use the
//! gate and durably coordinates any terminal projection.

use crate::contracts::verification::{
    CandidateReleasedProjection, VerificationDelivery, VerificationLifecycle,
};
use crate::runtime::events::{EventType, TurnEvent};

/// The frames a gated stream holds until its candidate is released.
pub const HELD_CANDIDATE_EVENT_TYPES: [EventType; 3] = [
    EventType::ContentBlockStart,
    EventType::ContentBlockDelta,
    EventType::ContentBlockStop,
];

/// Decide whether an internal turn event may reach a reader-facing stream.
///
/// `None` and `optimistic` retain the existing stream byte for byte: the
/// caller receives the original event unchanged. `gated` holds every
/// content-block frame rather than attempting to infer whether a delta is an
/// answer. Tool, state, heartbeat and subagent progress events remain
/// available to the caller. Held frames are intentionally never buffered or
/// replayed here; a successful decision is represented by one separate typed
/// candidate projection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CandidateDeliveryGate {
    pub delivery: Option<VerificationDelivery>,
    pub expected_run_id: Option<String>,
    pub expected_root_run_id: Option<String>,
}

impl CandidateDeliveryGate {
    /// Build the gate, refusing a gated one that carries no routing identity.
    pub fn new(
        delivery: Option<VerificationDelivery>,
        expected_run_id: Option<String>,
        expected_root_run_id: Option<String>,
    ) -> Result<Self, String> {
        let gate = Self {
            delivery,
            expected_run_id,
            expected_root_run_id,
        };
        gate.validate()?;
        Ok(gate)
    }

    /// Return whether reader-facing content must be held.
    pub fn is_gated(&self) -> bool {
        self.delivery == Some(VerificationDelivery::Gated)
    }

    /// Require immutable routing identity whenever delivery is gated.
    pub fn validate(&self) -> Result<(), String> {
        if !self.is_gated() {
            return Ok(());
        }
        let padded = |value: &Option<String>| match value {
            None => true,
            Some(text) => text.is_empty() || text.trim() != text,
        };
        if padded(&self.expected_run_id) {
            return Err("gated delivery requires a non-padded expected run_id".into());
        }
        if padded(&self.expected_root_run_id) {
            return Err("gated delivery requires a non-padded expected root_run_id".into());
        }
        Ok(())
    }

    /// Return whether an ordinary event may reach the public stream.
    ///
    /// In gated mode a release-shaped event is not sufficient proof of
    /// authorization. It is rejected even when its payload happens to resemble
    /// a projection; a durable delivery coordinator must validate the typed
    /// lifecycle through [`Self::release`] before it publishes.
    pub fn permits(&self, event: &TurnEvent) -> bool {
        !self.is_gated()
            || (!HELD_CANDIDATE_EVENT_TYPES.contains(&event.kind)
                && event.kind != EventType::CandidateReleased)
    }

    /// Validate a terminal lifecycle and return its typed projection.
    ///
    /// The lifecycle contract verifies the sealed candidate, report decision,
    /// evidence ledger and citation bindings. This boundary deliberately does
    /// not manufacture reader events: a durable delivery adapter must claim the
    /// projection, atomically emit it once, checkpoint completion, and recover
    /// either terminal outcome.
    pub fn release(
        &self,
        lifecycle: &VerificationLifecycle,
    ) -> Result<CandidateReleasedProjection, String> {
        if !self.is_gated() {
            return Err("candidate release capability requires gated delivery".into());
        }
        let projection = CandidateReleasedProjection::from_lifecycle(lifecycle)?;
        let candidate = lifecycle
            .candidate
            .as_ref()
            .ok_or_else(|| String::from("candidate release projection requires candidate"))?;
        let ledger = lifecycle.ledger.as_ref().ok_or_else(|| {
            String::from("candidate release projection requires a bound evidence ledger")
        })?;
        if Some(candidate.run_id.as_str()) != self.expected_run_id.as_deref() {
            return Err("candidate release run_id does not match delivery boundary".into());
        }
        if Some(ledger.attempt_owner.root_run_id.as_str()) != self.expected_root_run_id.as_deref() {
            return Err("candidate release root_run_id does not match delivery boundary".into());
        }
        Ok(projection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    #[test]
    fn an_ungated_gate_needs_no_routing_identity() {
        let gate = CandidateDeliveryGate::new(None, None, None).expect("gate");
        assert!(!gate.is_gated());
        let event = TurnEvent::new(EventType::ContentBlockDelta, "run", Map::new());
        assert!(gate.permits(&event));
    }

    #[test]
    fn a_gated_gate_refuses_a_padded_identity() {
        let refused = CandidateDeliveryGate::new(
            Some(VerificationDelivery::Gated),
            Some(" run ".into()),
            Some("root".into()),
        );
        assert!(refused.unwrap_err().contains("expected run_id"));
        let refused =
            CandidateDeliveryGate::new(Some(VerificationDelivery::Gated), Some("run".into()), None);
        assert!(refused.unwrap_err().contains("expected root_run_id"));
    }

    #[test]
    fn a_gated_gate_holds_content_frames_and_a_release_shaped_event() {
        let gate = CandidateDeliveryGate::new(
            Some(VerificationDelivery::Gated),
            Some("run".into()),
            Some("root".into()),
        )
        .expect("gate");
        for kind in HELD_CANDIDATE_EVENT_TYPES {
            assert!(!gate.permits(&TurnEvent::new(kind, "run", Map::new())));
        }
        assert!(!gate.permits(&TurnEvent::new(
            EventType::CandidateReleased,
            "run",
            Map::new()
        )));
        assert!(gate.permits(&TurnEvent::new(EventType::ToolResult, "run", Map::new())));
        assert!(gate.permits(&TurnEvent::new(EventType::MessageStop, "run", Map::new())));
    }

    #[test]
    fn an_ungated_gate_cannot_release() {
        let gate = CandidateDeliveryGate::new(Some(VerificationDelivery::Optimistic), None, None)
            .expect("gate");
        let err = gate.release(&VerificationLifecycle::default()).unwrap_err();
        assert!(err.contains("requires gated delivery"));
    }
}
