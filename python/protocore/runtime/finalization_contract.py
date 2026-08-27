# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The leader's ``<finalization_contract>`` block for declared deliverables — native.

The block is rendered into the system prompt at run start and read back into a
list of declarations once the model has answered. A malformed contract degrades
to no declarations rather than raising: the gate reads that as an unknown
outcome, which is the honest reading of a contract nobody can parse.
"""
from __future__ import annotations

import re
from typing import Final

from protocore._native.runtime.finalization_contract import (
    CONTRACT_CLOSE_TAG,
    CONTRACT_OPEN_TAG,
    _LEADER_FINALIZATION_CONTRACT_PROMPT,
    _PLACEHOLDER_PATHS,
    _RECEIPT_CHAT_ONLY_EN,
    _RECEIPT_CHAT_ONLY_RU,
    _RECEIPT_VISIBLE_EN,
    _RECEIPT_VISIBLE_RU,
    _is_placeholder_path,
    build_finalization_contract_block,
    parse_finalization_contract,
)

# The block a leader writes its contract in, built from the same two tags the
# parse is anchored on. The parse itself is native; a caller that wants to find
# the block in text of its own gets a real compiled pattern.
_CONTRACT_BLOCK_RE: Final[re.Pattern[str]] = re.compile(
    re.escape(CONTRACT_OPEN_TAG) + r"\s*(?P<body>.*?)\s*" + re.escape(CONTRACT_CLOSE_TAG),
    re.DOTALL,
)

__all__ = [
    "CONTRACT_CLOSE_TAG",
    "CONTRACT_OPEN_TAG",
    "_CONTRACT_BLOCK_RE",
    "_LEADER_FINALIZATION_CONTRACT_PROMPT",
    "_PLACEHOLDER_PATHS",
    "_RECEIPT_CHAT_ONLY_EN",
    "_RECEIPT_CHAT_ONLY_RU",
    "_RECEIPT_VISIBLE_EN",
    "_RECEIPT_VISIBLE_RU",
    "_is_placeholder_path",
    "build_finalization_contract_block",
    "parse_finalization_contract",
]
