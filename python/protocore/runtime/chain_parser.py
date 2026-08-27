# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Shell-grammar parser — native quote/escape state machine."""
from __future__ import annotations

from enum import StrEnum
from typing import Final

from protocore._native.runtime.chain_parser import CommandSegment, parse_chain


class ChainOperator(StrEnum):
    """Inter-command operator surfaced by :func:`parse_chain`."""

    PIPE = "|"
    AND = "&&"
    OR = "||"
    SEMI = ";"


# The operators the parser splits on, by width. The split itself is native;
# these state the same vocabulary as a value.
_TWO_CHAR_OPS: Final[frozenset[str]] = frozenset(["&&", "||"])
_ONE_CHAR_OPS: Final[frozenset[str]] = frozenset(["|", ";"])

__all__ = [
    "_ONE_CHAR_OPS",
    "_TWO_CHAR_OPS",
    "ChainOperator",
    "CommandSegment",
    "parse_chain",
]
