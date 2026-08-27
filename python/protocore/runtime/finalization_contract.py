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

from protocore._native.runtime.finalization_contract import (
    CONTRACT_CLOSE_TAG,
    CONTRACT_OPEN_TAG,
    build_finalization_contract_block,
    parse_finalization_contract,
)

__all__ = [
    "CONTRACT_CLOSE_TAG",
    "CONTRACT_OPEN_TAG",
    "build_finalization_contract_block",
    "parse_finalization_contract",
]
