// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/candidate_delivery.py @ 0e80b0c.
//!
//! Generic projection rules for verification-gated candidate delivery. The
//! gate works on typed turn events and sealed candidate contracts; it never
//! inspects generated prose, URLs, citations or tool names. The service that
//! owns a public event stream decides when to use it and durably coordinates
//! any terminal projection.

use crate::contracts::evidence::{
    CandidateReleasedProjection, VerificationDelivery, VerificationLifecycle,
};
use crate::runtime::events::{EventType, TurnEvent};

/// `_HELD_CANDIDATE_EVENT_TYPES` (`candidate_delivery.py:20`).
pub const HELD_CANDIDATE_EVENT_TYPES: [EventType; 3] = [
    EventType::ContentBlockStart,
    EventType::ContentBlockDelta,
    EventType::ContentBlockStop,
];

/// `ValueError` of the gate: its message is the reference's.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct CandidateDeliveryError(pub String);

fn error(text: &str) -> CandidateDeliveryError {
    CandidateDeliveryError(text.to_string())
}

/// `CandidateDeliveryGate` (`:30`): whether an internal turn event may reach
/// a reader-facing stream.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CandidateDeliveryGate {
    /// How candidates are delivered; `None` lets every event through.
    pub delivery: Option<VerificationDelivery>,
    /// The run whose events may pass.
    pub expected_run_id: Option<String>,
    /// The root run of the tree whose events may pass.
    pub expected_root_run_id: Option<String>,
}

/// `not s or s.strip() != s`: missing, empty or padded.
fn missing_or_padded(value: Option<&str>) -> bool {
    value.is_none_or(|text| text.is_empty() || text.trim() != text)
}

impl CandidateDeliveryGate {
    /// The dataclass's constructor with `__post_init__` (`:49`): a gated
    /// delivery needs both identities, unpadded.
    pub fn new(
        delivery: Option<VerificationDelivery>,
        expected_run_id: Option<String>,
        expected_root_run_id: Option<String>,
    ) -> Result<Self, CandidateDeliveryError> {
        let gate = Self {
            delivery,
            expected_run_id,
            expected_root_run_id,
        };
        gate.check()?;
        Ok(gate)
    }

    /// `__post_init__` (`:49-60`).
    pub fn check(&self) -> Result<(), CandidateDeliveryError> {
        if !self.is_gated() {
            return Ok(());
        }
        if missing_or_padded(self.expected_run_id.as_deref()) {
            return Err(error(
                "gated delivery requires a non-padded expected run_id",
            ));
        }
        if missing_or_padded(self.expected_root_run_id.as_deref()) {
            return Err(error(
                "gated delivery requires a non-padded expected root_run_id",
            ));
        }
        Ok(())
    }

    /// `is_gated` (`:45`).
    pub fn is_gated(&self) -> bool {
        self.delivery == Some(VerificationDelivery::Gated)
    }

    /// `permits(event)` (`:62`).
    pub fn permits(&self, event: &TurnEvent) -> bool {
        self.permits_type(event.kind)
    }

    /// [`permits`](Self::permits) on the event's type alone, which is all
    /// it reads.
    pub fn permits_type(&self, kind: EventType) -> bool {
        !self.is_gated()
            || (!HELD_CANDIDATE_EVENT_TYPES.contains(&kind) && kind != EventType::CandidateReleased)
    }

    /// `release(lifecycle)` (`:75`).
    pub fn release(
        &self,
        lifecycle: &VerificationLifecycle,
    ) -> Result<CandidateReleasedProjection, CandidateDeliveryError> {
        if !self.is_gated() {
            return Err(error(
                "candidate release capability requires gated delivery",
            ));
        }
        let projection = CandidateReleasedProjection::from_lifecycle(lifecycle)
            .map_err(CandidateDeliveryError)?;
        let Some(candidate) = &lifecycle.candidate else {
            return Err(error("candidate release projection requires candidate"));
        };
        let Some(ledger) = &lifecycle.ledger else {
            return Err(error(
                "candidate release projection requires a bound evidence ledger",
            ));
        };
        if Some(candidate.run_id.as_str()) != self.expected_run_id.as_deref() {
            return Err(error(
                "candidate release run_id does not match delivery boundary",
            ));
        }
        if Some(ledger.attempt_owner.root_run_id.as_str()) != self.expected_root_run_id.as_deref() {
            return Err(error(
                "candidate release root_run_id does not match delivery boundary",
            ));
        }
        Ok(projection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ungated_permits_everything() {
        let gate = CandidateDeliveryGate::default();
        assert!(gate.permits_type(EventType::ContentBlockDelta));
        assert!(gate.permits_type(EventType::CandidateReleased));
    }

    #[test]
    fn gated_holds_content_frames_and_release_shaped_events() {
        let gate = CandidateDeliveryGate::new(
            Some(VerificationDelivery::Gated),
            Some("run".into()),
            Some("root".into()),
        )
        .unwrap();
        for kind in HELD_CANDIDATE_EVENT_TYPES {
            assert!(!gate.permits_type(kind));
        }
        assert!(!gate.permits_type(EventType::CandidateReleased));
        assert!(gate.permits_type(EventType::StateChanged));
    }

    #[test]
    fn gated_needs_unpadded_identities() {
        let err = CandidateDeliveryGate::new(
            Some(VerificationDelivery::Gated),
            Some(" run".into()),
            Some("root".into()),
        )
        .unwrap_err();
        assert_eq!(
            err.0,
            "gated delivery requires a non-padded expected run_id"
        );
        let err =
            CandidateDeliveryGate::new(Some(VerificationDelivery::Gated), Some("run".into()), None)
                .unwrap_err();
        assert_eq!(
            err.0,
            "gated delivery requires a non-padded expected root_run_id"
        );
        assert!(
            CandidateDeliveryGate::new(Some(VerificationDelivery::Optimistic), None, None).is_ok()
        );
    }

    #[test]
    fn release_needs_gated_delivery() {
        let gate = CandidateDeliveryGate::default();
        let err = gate.release(&VerificationLifecycle::default()).unwrap_err();
        assert_eq!(
            err.0,
            "candidate release capability requires gated delivery"
        );
    }
}
