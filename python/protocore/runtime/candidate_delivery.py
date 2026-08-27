# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Projection rules for verification-gated candidate delivery — native."""
from __future__ import annotations

from typing import Final

from protocore._native.runtime.candidate_delivery import (
    CandidateDeliveryGate,
    held_candidate_event_types as _held_candidate_event_types,
)
from protocore.contracts.verification import VerificationDelivery
from protocore.runtime.events import EventType

_HELD_CANDIDATE_EVENT_TYPES: Final[frozenset[EventType]] = _held_candidate_event_types()

__all__ = [
    "_HELD_CANDIDATE_EVENT_TYPES",
    "CandidateDeliveryGate",
]
