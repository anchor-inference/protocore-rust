# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Attempt ledger types and runtime model.

The ledger records what artifacts a subagent attempt **declared** it created or
modified, and independently verifies their existence before the run finalizes.
The models are native; the wire vocabularies below stay ordinary ``Literal``
aliases so a caller can annotate against them.
"""
from __future__ import annotations

from datetime import datetime
from typing import Literal

from protocore._native.contracts.attempt_ledger import (
    _utc_now,
    AttemptLedger,
    AttemptRecord,
    DeliverableDeclaration,
    VerificationRecord,
)

DeliverableKind = Literal["file", "directory", "artifact_id"]
"""What kind of thing a declared deliverable is."""


SelfReportedStatus = Literal["success", "partial", "failure", "unknown"]
"""Subagent's own self-classification, recorded but not trusted blindly."""


RuntimeAttemptStatus = Literal[
    "succeeded",
    "failed_max_iter",
    "failed_provider",
    "failed_other",
]
"""Runtime's auto-classification of an attempt (orthogonal to self-report)."""


LedgerOutcome = Literal["completed", "partial", "failed", "unknown"]
"""Final outcome computed from declarations + verifications."""


__all__ = [
    "AttemptLedger",
    "AttemptRecord",
    "DeliverableDeclaration",
    "DeliverableKind",
    "LedgerOutcome",
    "RuntimeAttemptStatus",
    "SelfReportedStatus",
    "VerificationRecord",
    "_utc_now",
]
