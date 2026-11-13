# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``correctness_bind.fire_lifecycle`` on an engine that is not the wheel's.

The reference takes any engine; the native dispatch reads the native
engine's registrations, so another object is a loud ``UnbuiltError`` naming
the function, not a ``TypeError`` about a class the host never heard of.
"""
from __future__ import annotations

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import HookEvent
from protocore.runtime import correctness_bind


def test_another_engine_is_a_loud_refusal() -> None:
    class Config:
        run_id = "r"
        session_id = "s"
        tenant_id = "t"
        rc = LoopConstants()

    duck = type("E", (), {"config": Config(), "lifecycle_hooks": None})()
    with pytest.raises(UnbuiltError, match="fire_lifecycle"):
        correctness_bind.fire_lifecycle(duck, HookEvent.run_start, {"a": 1})
