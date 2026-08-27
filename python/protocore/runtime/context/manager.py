# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``ContextManager`` plus the layered context bundle — native."""
from __future__ import annotations

from protocore._native.runtime.context.manager import (
    ContextBundle,
    ContextManager,
    detect_active_language,
    estimate_history_tokens,
)

__all__ = [
    "ContextBundle",
    "ContextManager",
    "detect_active_language",
    "estimate_history_tokens",
]
