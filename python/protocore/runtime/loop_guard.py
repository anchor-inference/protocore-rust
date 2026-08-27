# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The repeating-stream and identical-tool loop guard — native."""
from __future__ import annotations

from typing import Literal

from protocore._native.runtime.loop_guard import (
    LoopGuardHit,
    _normalize_passage,
    canonical_tool_fingerprint,
    identical_tool_should_block,
    inspect_stream_repeat,
    repeating_tail_cut,
)

GuardKind = Literal["stream_repeat", "identical_tool"]

__all__ = [
    "GuardKind",
    "LoopGuardHit",
    "_normalize_passage",
    "canonical_tool_fingerprint",
    "identical_tool_should_block",
    "inspect_stream_repeat",
    "repeating_tail_cut",
]
