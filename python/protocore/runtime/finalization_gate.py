# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Finalization gate: verify declared deliverables and decide a run's outcome — native.

A subagent that writes the artifact and then runs out of iterations before
calling its terminal tool must not be reported as a failure with the file
sitting on disk. The gate stats what was declared, records what it found, and
hands the leader a framing with the concrete paths already in it.
"""
from __future__ import annotations

import logging
from typing import Protocol

from protocore._native.runtime.finalization_gate import (
    DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES,
    _FINALIZATION_PROMPT_FAILED_HEADER,
    _FINALIZATION_PROMPT_PARTIAL_HEADER,
    _FINALIZATION_PROMPT_SUCCESS_HEADER,
    _FINALIZATION_PROMPT_UNKNOWN,
    FinalizationDecision,
    WorkspaceStatResult,
    _format_paths_for_prompt,
    _schema_check_payload,
    _supports_schema_check,
    _verify_one,
    decide_finalization,
    verify_declared_deliverables,
)
from protocore.contracts.attempt_ledger import LedgerOutcome

logger = logging.getLogger(__name__)


class WorkspaceStatProtocol(Protocol):
    """Stat-only workspace facade for use by the finalization gate.

    The concrete implementation lives in the host and delegates to the same
    workspace runtime the subagent used. A protocol keeps the core free of any
    service-runtime import.
    """

    async def stat(self, path: str) -> WorkspaceStatResult: ...

    async def read_bytes(self, path: str, *, max_bytes: int) -> bytes | None:
        """Optional: enables content-hash and schema verification.

        Returns ``None`` when reading is not supported or the path is too
        large.
        """
        ...


__all__ = [
    "DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES",
    "_FINALIZATION_PROMPT_FAILED_HEADER",
    "_FINALIZATION_PROMPT_PARTIAL_HEADER",
    "_FINALIZATION_PROMPT_SUCCESS_HEADER",
    "_FINALIZATION_PROMPT_UNKNOWN",
    "FinalizationDecision",
    "WorkspaceStatProtocol",
    "WorkspaceStatResult",
    "_format_paths_for_prompt",
    "_schema_check_payload",
    "_supports_schema_check",
    "_verify_one",
    "decide_finalization",
    "logger",
    "verify_declared_deliverables",
]
