# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Default shell safety policy — native deny patterns for the shell tool."""
from __future__ import annotations

from enum import StrEnum

import re

from protocore._native.safety.shell import (
    _CMDPOS,
    _DENY_PATTERNS,
    DefaultShellSafetyPolicy,
    ShellPolicyDecision,
    ShellSafetyError,
)

# The deny list as Python patterns. The policy itself matches natively; this
# compiles the same patterns the native side is built from, for a caller that
# reads the list to explain a decision or to extend it.
_COMPILED = tuple(
    (re.compile(pattern, re.IGNORECASE), reason) for pattern, reason in _DENY_PATTERNS
)


class ShellPolicyVerdict(StrEnum):
    """Policy decision verdict."""

    allow = "allow"
    deny = "deny"


__all__ = [
    "_CMDPOS",
    "_COMPILED",
    "_DENY_PATTERNS",
    "DefaultShellSafetyPolicy",
    "ShellPolicyDecision",
    "ShellPolicyVerdict",
    "ShellSafetyError",
]
