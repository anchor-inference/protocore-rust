# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Compaction as a retained tail the next request cannot read past — native."""
from __future__ import annotations

from protocore._native.runtime.compact_checkpoint import (
    DEFAULT_TRACKED_TOOL_NAMES,
    CompactCheckpoint,
    apply_checkpoint,
    build_checkpoint,
    collect_file_op_facts,
    file_op_roles,
    overflow_should_compact,
)

#: The roles a file operation can be recorded under. Resolved once here rather
#: than while the native module is being created, because the enumeration it
#: reads lives in a facade that is still importing at that point.
FILE_OP_ROLES = file_op_roles()

__all__ = [
    "DEFAULT_TRACKED_TOOL_NAMES",
    "FILE_OP_ROLES",
    "CompactCheckpoint",
    "apply_checkpoint",
    "build_checkpoint",
    "collect_file_op_facts",
    "overflow_should_compact",
]
