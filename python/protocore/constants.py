# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Memory-safety caps — re-exported from the native crate."""
from __future__ import annotations

from protocore._native.constants import (
    DEFAULT_MODEL,
    MAX_ARTIFACTS,
    MAX_DATA_NESTING_DEPTH,
    MAX_DELEGATE_TASK_CHARS,
    MAX_ENVELOPE_PAYLOAD_CHARS,
    MAX_LLM_CALL_DETAILS,
    MAX_REPORT_EVENTS,
    MAX_STRUCTURED_JSON_CHARS,
    MAX_SUBAGENT_RUNS,
    MAX_TOOL_CALL_ARGUMENT_BYTES,
    MAX_TOOL_CALL_DETAILS,
    MAX_WARNINGS,
    PROTOCOL_COMPACTED_TOOL_RESULT_V1,
    PROTOCOL_VERSION,
)

__all__ = [
    "DEFAULT_MODEL",
    "MAX_ARTIFACTS",
    "MAX_DATA_NESTING_DEPTH",
    "MAX_DELEGATE_TASK_CHARS",
    "MAX_ENVELOPE_PAYLOAD_CHARS",
    "MAX_LLM_CALL_DETAILS",
    "MAX_REPORT_EVENTS",
    "MAX_STRUCTURED_JSON_CHARS",
    "MAX_SUBAGENT_RUNS",
    "MAX_TOOL_CALL_ARGUMENT_BYTES",
    "MAX_TOOL_CALL_DETAILS",
    "MAX_WARNINGS",
    "PROTOCOL_COMPACTED_TOOL_RESULT_V1",
    "PROTOCOL_VERSION",
]
