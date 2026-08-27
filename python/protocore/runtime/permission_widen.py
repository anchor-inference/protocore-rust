# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session-scoped approval widening: exact, program, or multiplexer verb — native."""
from __future__ import annotations

import re
from typing import Literal

from protocore._native.runtime.permission_widen import (
    CommandGrant,
    apply_widen,
    grant_covers,
    has_metachar_or_env,
    preview_widen,
)

GrantKind = Literal["exact", "program", "multiplexer_verb"]

# What makes a command line more than one command, and what makes a leading
# word an environment assignment rather than a program. The widening decides
# both natively; these are the same patterns as Python objects, for a caller
# that reads them to explain a refusal.
_METACHAR = re.compile(r"[|&;<>`$(){}]|&&|\|\|")
_ENV_ASSIGN = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*= ")

__all__ = [
    "_ENV_ASSIGN",
    "_METACHAR",
    "CommandGrant",
    "GrantKind",
    "apply_widen",
    "grant_covers",
    "has_metachar_or_env",
    "preview_widen",
]
