# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tree-wide concurrency budget for parallel subagent delegation — native."""
from __future__ import annotations

from protocore._native.runtime.subagent_budget import (
    _UNLIMITED_TREE_CAP,
    SubagentTreeBudget,
    SubagentTreePermit,
)

__all__ = [
    "_UNLIMITED_TREE_CAP",
    "SubagentTreeBudget",
    "SubagentTreePermit",
]
