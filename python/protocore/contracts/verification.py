# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Typed, domain-neutral contracts for candidate verification.

The models are native; the phase labels below stay ordinary ``StrEnum``
classes so a member is a ``str``, iterates, hashes, and serialises the way the
rest of the surface expects.
"""
from __future__ import annotations

from collections.abc import Mapping
from datetime import datetime
from enum import StrEnum
from typing import Any

from pydantic import StrictBool

from protocore._native.contracts.verification import (
    VERIFICATION_TRANSITIONS as _VERIFICATION_TRANSITION_PAIRS,
    _allow_absent_identifier,
    _canonical_digest,
    _canonical_frozen_object,
    _freeze_json,
    _freeze_json_object,
    _require_known_evidence_record_ids,
    _require_nonempty_identifier,
    _thaw_json,
    _thaw_json_object,
    _utcnow,
    ArtifactDeclaration,
    CandidateBundle,
    CandidateReleasedProjection,
    CitationSpan,
    EvidenceLedger,
    EvidenceLedgerReference,
    EvidenceProducerBinding,
    EvidenceRecord,
    InheritedEvidencePrefix,
    RequirementsManifest,
    ResolvedVerificationBinding,
    ResolvedVerificationCheck,
    RunTreeOrigin,
    VerificationBudget,
    VerificationCheckResult,
    VerificationCheckSelector,
    VerificationExecutionBindingReference,
    VerificationExecutionPlan,
    VerificationFinding,
    VerificationLifecycle,
    VerificationProfile,
    VerificationReport,
    VerificationResourceUse,
    assert_verification_transition,
    is_terminal_verification_state,
)
from protocore.contracts.types import ImageRefBlock, TextBlock


class DeliveryMode(StrEnum):
    """How a candidate is intended to be delivered to its reader."""

    inline = "inline"
    artifact = "artifact"
    both = "both"


class VerificationMode(StrEnum):
    """Policy posture selected for a verification profile."""

    shadow = "shadow"
    warn = "warn"
    enforce = "enforce"


class VerificationDelivery(StrEnum):
    """Visibility policy for candidate content while checks execute."""

    optimistic = "optimistic"
    gated = "gated"


class VerificationCheckStatus(StrEnum):
    """Outcome of one verification check."""

    passed = "pass"
    failed = "fail"
    error = "error"
    skipped = "skip"


class VerificationSeverity(StrEnum):
    """Ordered impact label supplied by a check implementation."""

    info = "info"
    low = "low"
    medium = "medium"
    high = "high"
    critical = "critical"


class ReleaseDecision(StrEnum):
    """The policy outcome recorded after verification."""

    release = "release"
    warn = "warn"
    block = "block"


class VerificationState(StrEnum):
    """Durable phase of an optional verification lifecycle."""

    not_requested = "not_requested"
    executing = "executing"
    candidate_ready = "candidate_ready"
    verifying = "verifying"
    repair_requested = "repair_requested"
    pickup = "pickup"
    released = "released"
    warned = "warned"
    blocked = "blocked"
    failed = "failed"
    cancelled = "cancelled"
    budget_exhausted = "budget_exhausted"


# The phases each phase may move to. The lifecycle asserts a move natively;
# this states the same table as a value, read from the same edges, for a caller
# that reads it to decide whether a move is possible before making it.
_VERIFICATION_TRANSITIONS: dict[VerificationState, frozenset[VerificationState]] = {
    VerificationState(state): frozenset(VerificationState(next) for next in allowed)
    for state, allowed in _VERIFICATION_TRANSITION_PAIRS
}

TERMINAL_VERIFICATION_STATES = frozenset(
    {
        VerificationState.released,
        VerificationState.warned,
        VerificationState.blocked,
        VerificationState.failed,
        VerificationState.cancelled,
        VerificationState.budget_exhausted,
    }
)


class InvalidVerificationTransitionError(ValueError):
    """Raised when a verification phase change violates the transition table."""

    def __init__(self, from_state: VerificationState, to_state: VerificationState) -> None:
        super().__init__(
            f"invalid VerificationState transition: {from_state.value} → {to_state.value}"
        )
        self.from_state = from_state
        self.to_state = to_state


__all__ = [
    "TERMINAL_VERIFICATION_STATES",
    "_VERIFICATION_TRANSITIONS",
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
    "_allow_absent_identifier",
    "_canonical_digest",
    "_canonical_frozen_object",
    "_freeze_json",
    "_freeze_json_object",
    "_require_known_evidence_record_ids",
    "_require_nonempty_identifier",
    "_thaw_json",
    "_thaw_json_object",
    "_utcnow",
    "assert_verification_transition",
    "is_terminal_verification_state",
]
