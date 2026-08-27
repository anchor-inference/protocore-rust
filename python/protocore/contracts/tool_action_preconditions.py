# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tool-action preconditions — native."""
from __future__ import annotations

from typing import Any

from protocore._native.contracts.tool_action_preconditions import (
    ALL_PREDICATE_KINDS,
    PREDICATE_KIND_ARGS_MATCH,
    PREDICATE_KIND_DOC_OBSERVED,
    PREDICATE_KIND_REF_OBSERVED,
    ToolActionPreconditionPredicate,
    ToolActionPreconditionResult,
    ToolActionPreconditionRule,
    ToolActionPreconditionSpec,
)

__all__ = [
    "ALL_PREDICATE_KINDS",
    "PREDICATE_KIND_ARGS_MATCH",
    "PREDICATE_KIND_DOC_OBSERVED",
    "PREDICATE_KIND_REF_OBSERVED",
    "ToolActionPreconditionPredicate",
    "ToolActionPreconditionResult",
    "ToolActionPreconditionRule",
    "ToolActionPreconditionSpec",
]
