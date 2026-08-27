# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The run wind-down: how a run that must stop early still answers — native."""
from __future__ import annotations

from protocore._native.runtime.soft_stop import (
    CAUSE_DEADLINE,
    _state_event,
    CAUSE_MAX_TURNS,
    CAUSE_OUTPUT_TOKEN_BUDGET,
    CAUSE_PROVIDER_ERROR,
    CAUSE_TOOL_CALL_BUDGET,
    CAUSES,
    NO_TOOL_SENTINEL,
    REASON_FINALIZED,
    REASON_NOTIFIED,
    REASON_WITHDRAWN,
    STAGE_FINALIZED,
    STAGE_NONE,
    STAGE_NOTIFIED,
    STAGE_WITHDRAWN,
    STOP_REASON,
    SYNTHETIC_RECOVERY_SOFT_STOP,
    cause,
    enter,
    finalize,
    is_armed,
    is_enabled,
    notification_text,
    restricted_policy,
    stage,
    terminal_surface,
    tools_withdrawn,
)
from protocore.logging_utils import get_logger

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)

__all__ = [
    "CAUSES",
    "CAUSE_DEADLINE",
    "CAUSE_MAX_TURNS",
    "CAUSE_OUTPUT_TOKEN_BUDGET",
    "CAUSE_PROVIDER_ERROR",
    "CAUSE_TOOL_CALL_BUDGET",
    "NO_TOOL_SENTINEL",
    "REASON_FINALIZED",
    "REASON_NOTIFIED",
    "REASON_WITHDRAWN",
    "STAGE_FINALIZED",
    "STAGE_NONE",
    "STAGE_NOTIFIED",
    "STAGE_WITHDRAWN",
    "STOP_REASON",
    "SYNTHETIC_RECOVERY_SOFT_STOP",
    "_logger",
    "_state_event",
    "cause",
    "enter",
    "finalize",
    "is_armed",
    "is_enabled",
    "notification_text",
    "restricted_policy",
    "stage",
    "terminal_surface",
    "tools_withdrawn",
]
