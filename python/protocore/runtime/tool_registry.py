# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""In-core ``ToolRegistry`` — native.

The default catalogue core ships. A host may substitute a database-backed
variant that adds tenant overrides and cross-process cache invalidation; it
satisfies the same :class:`~protocore.contracts.tool_registry.IToolRegistry`
Protocol.
"""
from __future__ import annotations

from protocore._native.runtime.tool_registry import ToolRegistry, _search_hint
from protocore.runtime.tool_retrieval import ToolRetrievalCandidate

__all__ = [
    "ToolRegistry",
    "ToolRetrievalCandidate",
    "_search_hint",
]
