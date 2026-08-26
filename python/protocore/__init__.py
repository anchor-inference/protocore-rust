# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Protocore — Rust translation (native core + Python facade).

This package is **not** a drop-in replacement yet. The import name is
already ``protocore`` so hosts will not have to change it; the public
surface is filled in as community files are exported. The intended
runtime is a GIL-free native loop (``docs/native.md``). See
``docs/substitution.md`` before installing this over the community
wheel.
"""
from __future__ import annotations

from protocore.constants import (
    DEFAULT_MODEL,
    MAX_ARTIFACTS,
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
from protocore.contracts.runtime_constants import RuntimeConstants, RuntimeConstantsProvider

__version__ = "2.0.0a3"
__upstream_commit__ = "c326b1a7ad6eab880a37e98d4d48a8ba9fba52d4"

__all__ = [
    "DEFAULT_MODEL",
    "MAX_ARTIFACTS",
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
    "RuntimeConstants",
    "RuntimeConstantsProvider",
    "__upstream_commit__",
    "__version__",
]
