# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``correctness_bind.fire_lifecycle`` takes any engine, as the reference does.

The reference's function reads the engine through its own attributes
(``lifecycle_hooks``, ``config.rc.typed_hooks_enabled``,
``correctness_bind.py:55-106``): with nothing registered for the coordinate
the payload comes back with no event, and a registry's dispatch is awaited.
An engine that is not the wheel's is read the same way.
"""
from __future__ import annotations

from types import SimpleNamespace
from typing import Any

import pytest

from protocore.contracts.middleware import LifecycleOutcome, LifecycleVerdict
from protocore.contracts.types import HookEvent
from protocore.runtime.correctness_bind import fire_lifecycle
from protocore.runtime.events import EventType


def _engine(registry: Any, enabled: bool = True) -> Any:
    return SimpleNamespace(
        lifecycle_hooks=registry,
        config=SimpleNamespace(
            run_id="r", session_id="s", tenant_id="t", rc=SimpleNamespace(typed_hooks_enabled=enabled)
        ),
    )


class _Registry:
    def __init__(self, registered: bool) -> None:
        self.registered = registered
        self.contexts: list[Any] = []

    def registrations(self, point: Any) -> list[Any]:
        return [object()] if self.registered else []

    async def dispatch(self, ctx: Any) -> LifecycleOutcome:
        self.contexts.append(ctx)
        return LifecycleOutcome(verdict=LifecycleVerdict.deny, reason="no", decided_by="owner", payload=ctx.payload)


@pytest.mark.asyncio
@pytest.mark.parametrize(
    "engine",
    [_engine(None), _engine(_Registry(True), enabled=False), _engine(_Registry(False))],
    ids=["no-registry", "seam-off", "nothing-registered"],
)
async def test_a_coordinate_nobody_listens_to_is_the_payload_back(engine: Any) -> None:
    outcome, event = await fire_lifecycle(engine, HookEvent.pre_tool_use, {"a": 1})
    assert isinstance(outcome, LifecycleOutcome)
    assert outcome.allowed and outcome.payload == {"a": 1}
    assert event is None


@pytest.mark.asyncio
async def test_a_registry_of_another_engine_is_dispatched_to() -> None:
    registry = _Registry(True)
    outcome, event = await fire_lifecycle(_engine(registry), HookEvent.pre_tool_use, {"a": 1})
    assert outcome.verdict is LifecycleVerdict.deny
    (ctx,) = registry.contexts
    assert (ctx.run_id, ctx.session_id, ctx.tenant_id, ctx.payload) == ("r", "s", "t", {"a": 1})
    assert event.type is EventType.HOOK_FIRED
    assert event.payload == {"hook": "pre_tool_use", "decision": "deny", "reason": "no", "decided_by": "owner"}


# ---- `lifecycle_registry` asked by its module name -------------------------------------

from protocore.runtime import correctness_bind  # noqa: E402


@pytest.mark.parametrize(
    ("engine", "found"),
    [(_engine(None), False), (_engine(_Registry(True), enabled=False), False), (_engine(_Registry(False)), True)],
    ids=["no-registry", "seam-off", "live"],
)
def test_lifecycle_registry_answers_the_live_registry_or_none(engine: Any, found: bool) -> None:
    registry = correctness_bind.lifecycle_registry(engine)
    assert (registry is engine.lifecycle_hooks) if found else registry is None


def test_lifecycle_registry_of_an_engine_without_one_is_none() -> None:
    assert correctness_bind.lifecycle_registry(SimpleNamespace()) is None


@pytest.mark.asyncio
async def test_a_replaced_lifecycle_registry_is_the_one_fire_lifecycle_asks(monkeypatch: pytest.MonkeyPatch) -> None:
    # The pin's `fire_lifecycle` calls `lifecycle_registry(engine)`, a global
    # of its module: a host that replaces it decides the registry.
    asked: list[Any] = []
    registry = _Registry(True)

    def replaced(engine: Any) -> Any:
        asked.append(engine)
        return registry

    monkeypatch.setattr(correctness_bind, "lifecycle_registry", replaced)
    engine = _engine(None)
    outcome, event = await correctness_bind.fire_lifecycle(engine, HookEvent.pre_tool_use, {"a": 1})
    assert asked == [engine]
    assert outcome.verdict is LifecycleVerdict.deny
    assert event is not None and event.payload["decision"] == "deny"
