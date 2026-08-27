# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""In-memory buffer for :class:`TurnEvent` — a fixture, not a transport."""
from __future__ import annotations

from protocore._native.runtime.events.memory import InMemoryTurnEventBuffer

__all__ = ["InMemoryTurnEventBuffer"]
