# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Default shell safety policy — native deny patterns for the shell tool."""
from __future__ import annotations

from enum import StrEnum

from protocore._native.safety.shell import (
    DefaultShellSafetyPolicy,
    ShellPolicyDecision,
    ShellSafetyError,
)


class ShellPolicyVerdict(StrEnum):
    """Policy decision verdict."""

    allow = "allow"
    deny = "deny"


__all__ = [
    "DefaultShellSafetyPolicy",
    "ShellPolicyDecision",
    "ShellPolicyVerdict",
    "ShellSafetyError",
]
