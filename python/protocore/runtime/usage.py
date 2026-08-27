# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Per-engine token usage accumulator — native.

A simple monotonic counter. The cache fields let a message_stop surface a
real-time hit rate alongside the input and output totals.
"""
from __future__ import annotations

from protocore._native.runtime.usage import TokenUsage

__all__ = ["TokenUsage"]
