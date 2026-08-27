# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Host-registered typed hooks — native."""
from __future__ import annotations

from typing import Any, Literal

from protocore._native.runtime.typed_hooks import (
    PUBLISHED_HOOKS,
    HookOutcome,
    HookRegistry,
    dispatch_hook,
    refuse_hooks_when_disabled,
)

HookName = str
HookDecision = Literal["allow", "deny", "require_approval", "rewrite"]

__all__ = [
    "PUBLISHED_HOOKS",
    "HookDecision",
    "HookName",
    "HookOutcome",
    "HookRegistry",
    "dispatch_hook",
    "refuse_hooks_when_disabled",
]
