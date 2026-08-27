# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Context-time tool catalog assembly — native.

The loop owns the timing; this owns the shape of the answer. Pinned tools
survive the retrieval clip, and the result is sorted by name so the prompt
prefix a provider has already read stays the prefix it reads next turn.
"""
from __future__ import annotations

from protocore._native.runtime.tool_pool import (
    assemble_tool_pool,
    assemble_tool_pool_from_concrete,
)

__all__ = ["assemble_tool_pool", "assemble_tool_pool_from_concrete"]
