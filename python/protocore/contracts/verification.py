# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Verification contracts — native models, Python error type."""
from __future__ import annotations

from protocore._native.contracts.verification import (
    TERMINAL_VERIFICATION_STATES,
    ArtifactDeclaration,
    CandidateBundle,
    CandidateReleasedProjection,
    CitationSpan,
    DeliveryMode,
    EvidenceLedger,
    EvidenceLedgerReference,
    EvidenceProducerBinding,
    EvidenceRecord,
    InheritedEvidencePrefix,
    ReleaseDecision,
    RequirementsManifest,
    ResolvedVerificationBinding,
    ResolvedVerificationCheck,
    RunTreeOrigin,
    VerificationBudget,
    VerificationCheckResult,
    VerificationCheckSelector,
    VerificationCheckStatus,
    VerificationDelivery,
    VerificationExecutionBindingReference,
    VerificationExecutionPlan,
    VerificationFinding,
    VerificationLifecycle,
    VerificationMode,
    VerificationProfile,
    VerificationReport,
    VerificationResourceUse,
    VerificationSeverity,
    VerificationState,
    assert_verification_transition,
    is_terminal_verification_state,
)


class InvalidVerificationTransitionError(ValueError):
    def __init__(self, from_state: VerificationState, to_state: VerificationState) -> None:
        super().__init__(
            f"invalid VerificationState transition: {from_state} → {to_state}"
        )
        self.from_state = from_state
        self.to_state = to_state


__all__ = [
    "TERMINAL_VERIFICATION_STATES",
    "ArtifactDeclaration",
    "CandidateBundle",
    "CandidateReleasedProjection",
    "CitationSpan",
    "DeliveryMode",
    "EvidenceLedger",
    "EvidenceLedgerReference",
    "EvidenceProducerBinding",
    "EvidenceRecord",
    "InheritedEvidencePrefix",
    "InvalidVerificationTransitionError",
    "ReleaseDecision",
    "RequirementsManifest",
    "ResolvedVerificationBinding",
    "ResolvedVerificationCheck",
    "RunTreeOrigin",
    "VerificationBudget",
    "VerificationCheckResult",
    "VerificationCheckSelector",
    "VerificationCheckStatus",
    "VerificationDelivery",
    "VerificationExecutionBindingReference",
    "VerificationExecutionPlan",
    "VerificationFinding",
    "VerificationLifecycle",
    "VerificationMode",
    "VerificationProfile",
    "VerificationReport",
    "VerificationResourceUse",
    "VerificationSeverity",
    "VerificationState",
    "assert_verification_transition",
    "is_terminal_verification_state",
]
