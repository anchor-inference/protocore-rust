# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""RuntimeConstants — native snapshot generated from the field catalog."""
from __future__ import annotations

from typing import Literal, Protocol, runtime_checkable

from protocore._native.contracts.runtime_constants import RuntimeConstants
from protocore.contracts.terminal_answer_validation import TerminalAnswerValidationSpec
from protocore.contracts.tool_action_preconditions import ToolActionPreconditionSpec


@runtime_checkable
class RuntimeConstantsProvider(Protocol):
    """Provider Protocol — the host reads PG, watches Redis, builds snapshots."""

    async def get(self, tenant_id: str) -> RuntimeConstants:
        """Return the latest snapshot for ``tenant_id``."""
        ...


__all__ = ["RuntimeConstants", "RuntimeConstantsProvider"]
