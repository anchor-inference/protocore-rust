# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host ``ILifecycleRegistry`` as a port, driven by the stub engine.

``registrations`` reads the pin's ``LifecycleRegistration`` objects (the
facade's dataclass, handler included) into the crate's; ``around`` hands the
host a ``next_`` that runs the rest of the chain as a native coroutine.
"""
from __future__ import annotations

import types

import pytest

from protocore._rs import native as ext
from protocore.contracts.middleware import (
    ANY_SCOPE,
    LifecycleContext,
    LifecycleOutcome,
    LifecycleRegistration,
    LifecycleScope,
    RegistrationKind,
)
from protocore.contracts.types import HookEvent
from protocore.hooks import HookManager
from protocore.native import run_generator

_TestEngine = getattr(ext, "_TestEngine", None)
pytestmark = pytest.mark.skipif(_TestEngine is None, reason="needs a wheel built with rt-testing")


class Anything:
    pass


def engine(registry):
    e = _TestEngine(**{k: Anything() for k in ("llm", "tools", "events", "hooks", "skills", "blobs")})
    e.set("lifecycle", registry)
    return e


async def collect(e, script):
    turn = types.SimpleNamespace(open=lambda: e.open_turn(list(script)))
    return [x async for x in run_generator(None, turn)]


def _noop(_ctx):
    return None


class Registry:
    """A registry written in Python: registrations and the chain are its own."""

    def __init__(self, registrations=(), around=None):
        self._registrations = tuple(registrations)
        self._around = around
        self.asked: list[object] = []

    def register(self, *args, **kwargs):  # pragma: no cover - never called
        raise AssertionError

    def registrations(self, point=None):
        self.asked.append(point)
        return tuple(r for r in self._registrations if point is None or r.point is point)

    async def dispatch(self, context):  # pragma: no cover - never called
        raise AssertionError

    async def around(self, context, next_):
        return await self._around(context, next_)


async def test_a_registration_of_the_pins_dataclass_is_read_field_by_field() -> None:
    scoped = LifecycleScope(run_id="r-7")
    registry = Registry(
        [
            LifecycleRegistration(
                point=HookEvent.run_start,
                kind=RegistrationKind.decide,
                owner="policy",
                handler=_noop,
                scope=scoped,
                priority=5,
                timeout_s=2.5,
                seq=9,
            ),
            LifecycleRegistration(
                point=HookEvent.turn_end,
                kind=RegistrationKind.observe,
                owner="audit",
                handler=_noop,
            ),
        ]
    )
    rows = await collect(engine(registry), [("registrations", "run_start"), ("registrations",)])
    assert rows[0] == [["policy", "decide", "run_start", 5, 9, 2.5, "r-7"]]
    assert rows[1] == [
        ["policy", "decide", "run_start", 5, 9, 2.5, "r-7"],
        ["audit", "observe", "turn_end", 100, 0, None, None],
    ]
    assert registry.asked == [HookEvent.run_start, None]
    assert ANY_SCOPE.run_id is None


async def test_the_native_registry_hands_its_registrations_back() -> None:
    registry = HookManager()
    registry.register(HookEvent.run_start, RegistrationKind.observe, _noop, owner="b", priority=7)
    registry.register(HookEvent.run_start, RegistrationKind.decide, _noop, owner="a", priority=1)
    rows = await collect(engine(registry), [("registrations", "run_start"), ("registrations", "turn_end")])
    assert [(r[0], r[1], r[3]) for r in rows[0]] == [("a", "decide", 1), ("b", "observe", 7)]
    assert rows[1] == []
