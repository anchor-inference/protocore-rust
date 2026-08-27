# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Lean tool-surface contract — native."""
from __future__ import annotations

from protocore._native.contracts.lean_tool_surface import (
    SCHEMA_DOCUMENTS as _SCHEMA_DOCUMENTS,
    _DESCRIPTIONS,
    GROUNDING_TRACKED_TOOLS,
    LEAN_TOOL_ANSWER,
    LEAN_TOOL_EXEC,
    LEAN_TOOL_FIND,
    LEAN_TOOL_NAMES,
    LEAN_TOOL_READ,
    LEAN_TOOL_READ_SILENT,
    LEAN_TOOL_SEARCH,
    LEAN_TOOL_WRITE,
    TOOL_SURFACE_PROFILE_LEAN,
    TOOL_SURFACE_PROFILE_LEGACY,
    TOOL_SURFACE_PROFILES,
    is_lean_tool,
    lean_tool_definition,
    lean_tool_surface,
    select_tool_surface_profile,
)

from protocore.contracts.types import ToolParameterSchema

# Each lean tool's parameter schema, read back as the model class from the same
# documents the surface itself is built from — so the schema a caller reads off
# this module and the one the tool is published with cannot differ.
_SCHEMAS: dict[str, ToolParameterSchema] = {
    name: ToolParameterSchema.model_validate(document)
    for name, document in _SCHEMA_DOCUMENTS.items()
}

_EXEC_SCHEMA = _SCHEMAS[LEAN_TOOL_EXEC]
_READ_SCHEMA = _SCHEMAS[LEAN_TOOL_READ]
_READ_SILENT_SCHEMA = _SCHEMAS[LEAN_TOOL_READ_SILENT]
_WRITE_SCHEMA = _SCHEMAS[LEAN_TOOL_WRITE]
_FIND_SCHEMA = _SCHEMAS[LEAN_TOOL_FIND]
_SEARCH_SCHEMA = _SCHEMAS[LEAN_TOOL_SEARCH]
_ANSWER_SCHEMA = _SCHEMAS[LEAN_TOOL_ANSWER]

__all__ = [
    "GROUNDING_TRACKED_TOOLS",
    "LEAN_TOOL_ANSWER",
    "LEAN_TOOL_EXEC",
    "LEAN_TOOL_FIND",
    "LEAN_TOOL_NAMES",
    "LEAN_TOOL_READ",
    "LEAN_TOOL_READ_SILENT",
    "LEAN_TOOL_SEARCH",
    "LEAN_TOOL_WRITE",
    "TOOL_SURFACE_PROFILES",
    "TOOL_SURFACE_PROFILE_LEAN",
    "TOOL_SURFACE_PROFILE_LEGACY",
    "_ANSWER_SCHEMA",
    "_DESCRIPTIONS",
    "_EXEC_SCHEMA",
    "_FIND_SCHEMA",
    "_READ_SCHEMA",
    "_READ_SILENT_SCHEMA",
    "_SCHEMAS",
    "_SEARCH_SCHEMA",
    "_WRITE_SCHEMA",
    "is_lean_tool",
    "lean_tool_definition",
    "lean_tool_surface",
    "select_tool_surface_profile",
]
