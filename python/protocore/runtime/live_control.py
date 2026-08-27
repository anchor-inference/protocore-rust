# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Steer and follow-up queues, live model and thinking — native.

The two vocabularies stay in Python: they are typing aliases rather than
runtime objects an extension type can carry.
"""
from __future__ import annotations

from typing import Any, Literal

from protocore._native.runtime.live_control import (
    QueuedPrompt,
    enqueue,
    lease_key,
    new_queued_prompt,
    place_items,
    placed_as_user_message,
    restore_queued_prompts,
    validate_thinking_for_mode,
)

QueueKind = Literal["steer", "follow_up"]
QueueMode = Literal["one-at-a-time", "all"]
# Named so the public helper signatures do not have to carry the import noise
# of a Sequence annotation.
SequenceLike = list[QueuedPrompt]

__all__ = [
    "QueueKind",
    "QueueMode",
    "QueuedPrompt",
    "SequenceLike",
    "enqueue",
    "lease_key",
    "new_queued_prompt",
    "place_items",
    "placed_as_user_message",
    "restore_queued_prompts",
    "validate_thinking_for_mode",
]
