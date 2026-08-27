# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""In-core provider helpers.

Ships the translation between the stream-event shape a provider adapter emits
and the delta shape the turn loop is wired against, so the loop works against
any provider on either pathway. The in-memory provider itself lives in
``protocore.tests_support.adapters``.
"""
from __future__ import annotations

from protocore.runtime.llm.delta_bridge import (
    delta_to_turn_events,
    stream_events_to_provider_deltas,
)

__all__ = ["delta_to_turn_events", "stream_events_to_provider_deltas"]
