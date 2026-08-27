# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``TurnEvent`` envelope — native.

Distinct from :class:`protocore.contracts.types.Event`, the durable row a host
persists: :class:`TurnEvent` is the in-flight, in-loop primitive the executor
converts to an :class:`~protocore.contracts.types.Event` before emitting it.
"""
from __future__ import annotations

from typing import Any

from protocore._native.runtime.events.envelope import TurnEvent, _utcnow_ms
from protocore.runtime.events.types import EventType

__all__ = [
    "EventType",
    "TurnEvent",
    "_utcnow_ms",
]
