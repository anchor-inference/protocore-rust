# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Append-only usage ledger — native.

The kind alias stays in Python: it is typing vocabulary rather than a runtime
object an extension type can carry.
"""
from __future__ import annotations

from protocore._native.runtime.usage_ledger import (
    UsageRow,
    append_usage,
    from_seq,
    refuse_ledger_when_disabled,
    session_total,
)

UsageKind = str

__all__ = [
    "UsageKind",
    "UsageRow",
    "append_usage",
    "from_seq",
    "refuse_ledger_when_disabled",
    "session_total",
]
