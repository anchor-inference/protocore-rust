# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Named lanes over a shared history — native."""
from __future__ import annotations

from protocore._native.runtime.lanes import (
    MAIN,
    Lane,
    acquire_lane,
    create_lane,
    ensure_main,
    mark_diverged,
    refuse_lanes_when_disabled,
    release_lane,
    reviewer_blocks_main,
)

__all__ = [
    "MAIN",
    "Lane",
    "acquire_lane",
    "create_lane",
    "ensure_main",
    "mark_diverged",
    "refuse_lanes_when_disabled",
    "release_lane",
    "reviewer_blocks_main",
]
