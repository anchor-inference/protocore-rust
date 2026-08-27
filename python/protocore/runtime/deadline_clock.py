# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Restore one deadline budget across a snapshot resume — native."""
from __future__ import annotations

from protocore._native.runtime.deadline_clock import (
    DeadlineClockRestore,
    InvalidDeadlineSnapshot,
    consumed_deadline_seconds,
    parse_deadline_seconds,
    restore_deadline_clock,
)

__all__ = [
    "DeadlineClockRestore",
    "InvalidDeadlineSnapshot",
    "consumed_deadline_seconds",
    "parse_deadline_seconds",
    "restore_deadline_clock",
]
