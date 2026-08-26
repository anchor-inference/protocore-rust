# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Chunkable content-mutation predicate — native."""
from __future__ import annotations

from protocore._native.contracts.tool_chunking import (
    CHUNKABLE_CONTENT_FIELD,
    CHUNKABLE_CONTENT_MUTATION_ALLOWLIST,
    CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY,
    is_chunkable_content_mutation,
)

__all__ = [
    "CHUNKABLE_CONTENT_FIELD",
    "CHUNKABLE_CONTENT_MUTATION_ALLOWLIST",
    "CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY",
    "is_chunkable_content_mutation",
]
