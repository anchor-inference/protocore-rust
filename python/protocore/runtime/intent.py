# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Intent commit and replay policy for mutating tools — native.

The two string aliases stay in Python: they are typing vocabulary, and a
``Literal`` is not a runtime object an extension type can carry.
"""
from __future__ import annotations

from typing import Literal

from protocore._native.runtime.intent import (
    IntentRecord,
    commit_intent,
    interrupt_intent,
    refuse_intent_when_disabled,
    replay_policy_for,
    resume_open_intents,
    settle_intent,
    should_dispatch,
    should_skip_never_replay,
)

ReplayPolicy = Literal["never", "safe"]
IntentStatus = Literal["open", "settled", "interrupted"]

__all__ = [
    "IntentRecord",
    "IntentStatus",
    "ReplayPolicy",
    "commit_intent",
    "interrupt_intent",
    "refuse_intent_when_disabled",
    "replay_policy_for",
    "resume_open_intents",
    "settle_intent",
    "should_dispatch",
    "should_skip_never_replay",
]
