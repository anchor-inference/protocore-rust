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
from protocore.contracts.types import Message, ToolDefinition
from protocore.logging_utils import get_logger
from protocore.runtime.context.budgets import TokenBudgets

# The module's own logger. Everything here logs natively; this is the same
# logger under the same name, for a caller that reaches for it to raise or
# lower what this module says.
_logger = get_logger(__name__)

__all__ = [
    "ContextBundle",
    "ContextManager",
    "_logger",
    "detect_active_language",
    "estimate_history_tokens",
]
