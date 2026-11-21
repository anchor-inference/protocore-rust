# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass of a native turn-policy class.

``apply`` replaced in a subclass is what the turn calls (the parity matrix
shows it); a private step of the pin's class (``_recover``, ``_converge``, ...)
replaced in a subclass is refused out loud when the policy is applied, because
the native policy runs its own step and would never call the replacement.
"""
from __future__ import annotations

from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.turn_policy import TurnContext, TurnCoordinate, TurnFlags
from protocore.runtime.turn_policies.cancellation import CancellationPolicy
from protocore.runtime.turn_policies.longfile import LongFileConvergencePolicy


class _Engine:
    stop_requested = False


def _turn(coordinate: TurnCoordinate) -> TurnContext:
    return TurnContext(engine=_Engine(), flags=TurnFlags(), coordinate=coordinate)


async def _nothing(_engine: Any) -> Any:
    return
    yield  # pragma: no cover


async def test_a_replaced_private_step_is_refused() -> None:
    # A subclass that redefines the step is refused where it is made.
    with pytest.raises(UnbuiltError, match="_converge"):
        class Mine(LongFileConvergencePolicy):
            async def _converge(self, turn: Any) -> Any:  # pragma: no cover - never reached
                yield None


async def test_a_step_replaced_on_the_class_is_refused_when_applied() -> None:
    class Mine(LongFileConvergencePolicy):
        pass

    async def _converge(self: Any, turn: Any) -> Any:  # pragma: no cover - never reached
        yield None

    Mine._converge = _converge  # type: ignore[attr-defined]
    policy = Mine(seal=_nothing, drive=_nothing)
    # ``apply`` is an async generator function, as the pin's: the refusal
    # comes with its first step.
    with pytest.raises(UnbuiltError, match="_converge"):
        async for _ in policy.apply(_turn(TurnCoordinate.turn_end)):
            pass


async def test_the_constructor_keeps_the_callables_and_a_subclass_its_state() -> None:
    class Counted(CancellationPolicy):
        def __init__(self, **kwargs: Any) -> None:
            super().__init__(**kwargs)
            self.applied = 0

        async def apply(self, turn: TurnContext) -> Any:  # type: ignore[override]
            self.applied += 1
            async for event in super().apply(turn):
                yield event

    policy = Counted(teardown=_nothing)
    assert policy._teardown is _nothing
    assert Counted.name == "cancellation"
    assert [e async for e in policy.apply(_turn(TurnCoordinate.cancel_checkpoint))] == []
    assert policy.applied == 1
    assert isinstance(policy, CancellationPolicy)
