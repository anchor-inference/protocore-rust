# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Between the provider's stream events and the loop's deltas — native."""
from __future__ import annotations

from protocore._native.runtime.llm.delta_bridge import (
    delta_to_turn_events,
    stream_events_to_provider_deltas,
)

__all__ = ["delta_to_turn_events", "stream_events_to_provider_deltas"]
