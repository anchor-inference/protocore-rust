# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Per-turn streaming event taxonomy plus its envelope.

The taxonomy and the envelope live in the core; a Redis Stream adapter lives in
the host. Distinct from :class:`protocore.contracts.types.Event`, the durable
record persisted through :class:`~protocore.contracts.events.IEventStream` — a
:class:`TurnEvent` becomes one of those on its way out.
"""
from __future__ import annotations

from protocore.runtime.events.envelope import TurnEvent
from protocore.runtime.events.memory import InMemoryTurnEventBuffer
from protocore.runtime.events.types import BlockVisibility, EventType

__all__ = [
    "BlockVisibility",
    "EventType",
    "InMemoryTurnEventBuffer",
    "TurnEvent",
]
