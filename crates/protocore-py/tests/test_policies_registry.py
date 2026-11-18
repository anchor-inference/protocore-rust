# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The turn-policy registry on the wheel: the core's order, the index by
coordinate, substitution by name, and the refusal of an unknown name."""
from __future__ import annotations

import pytest

from protocore.contracts.turn_policy import TurnCoordinate
from protocore.runtime.turn_policies import (
    TURN_POLICY_ORDER,
    RunCounter,
    TurnPolicyRegistry,
    UnknownTurnPolicyError,
    _order_index,
)


class _Policy:
    def __init__(self, name: str, *coordinates: TurnCoordinate) -> None:
        self.name = name
        self.coordinates = frozenset(coordinates)


def test_the_order_is_the_cores() -> None:
    assert TURN_POLICY_ORDER[0] == "longfile_convergence"
    assert TURN_POLICY_ORDER[-1] == "cancellation"
    assert len(TURN_POLICY_ORDER) == 13
    assert _order_index(_Policy("run_ceilings")) == 1


def test_policies_are_kept_in_the_cores_order_and_indexed_by_coordinate() -> None:
    late = _Policy("cancellation", TurnCoordinate.finish_nudge)
    early = _Policy("longfile_convergence", TurnCoordinate.finish_nudge, TurnCoordinate.turn_start)
    registry = TurnPolicyRegistry([late, early])
    assert registry.policies == (early, late)
    assert registry.at(TurnCoordinate.finish_nudge) == (early, late)
    assert registry.at(TurnCoordinate.turn_start) == (early,)
    assert registry.at(TurnCoordinate.turn_end) == ()


def test_a_merge_substitutes_by_name_and_keeps_the_rest() -> None:
    mine = _Policy("cancellation", TurnCoordinate.finish_nudge)
    bound = _Policy("run_ceilings", TurnCoordinate.turn_start)
    theirs = _Policy("cancellation", TurnCoordinate.turn_end)
    merged = TurnPolicyRegistry([mine, bound]).merged_with(TurnPolicyRegistry([theirs]))
    assert merged.policies == (bound, theirs)
    assert merged.at(TurnCoordinate.finish_nudge) == ()


def test_an_unknown_name_is_refused_at_construction() -> None:
    with pytest.raises(UnknownTurnPolicyError) as raised:
        TurnPolicyRegistry([_Policy("mine")])
    assert raised.value.name == "mine"


def test_run_counter_is_the_pins_dataclass() -> None:
    counter = RunCounter(read=len, charge=len, reset=print)
    assert counter.read is len


class _Answering:
    def __init__(self, name: str, directive: str, **grants: object) -> None:
        self.name = name
        self.coordinates = frozenset({TurnCoordinate.terminal_tool_finish})
        self.directive = directive
        self.grants = grants
        self.seen: list[object] = []

    async def apply(self, turn: object):  # noqa: ANN201 - an async generator
        from protocore.contracts.turn_policy import TurnDirective
        from protocore.runtime.events import EventType, TurnEvent

        self.seen.append(turn.outcome)
        yield TurnEvent(type=EventType.STATE_CHANGED, run_id="r", payload={"by": self.name})
        turn.outcome.directive = TurnDirective(self.directive)
        for key, value in self.grants.items():
            setattr(turn.outcome, key, value)


class _Turn:
    def __init__(self) -> None:
        from protocore.contracts.turn_policy import TurnPolicyOutcome

        self.coordinate = TurnCoordinate.terminal_tool_finish
        self.outcome = TurnPolicyOutcome()


async def test_apply_consults_in_order_and_accumulates_the_grants() -> None:
    first = _Answering("longfile_convergence", "proceed", extra_turn=True, reason="a", turn_budget=4)
    second = _Answering("terminal_tool_finish", "end_turn", reason="b")
    third = _Answering("cancellation", "proceed")
    third.coordinates = first.coordinates
    turn = _Turn()
    before = turn.outcome
    events = [e async for e in TurnPolicyRegistry([third, second, first]).apply(turn)]
    assert [e.payload["by"] for e in events] == ["longfile_convergence", "terminal_tool_finish"]
    # Each policy answers into an outcome of its own; the turn is left with the grants.
    assert first.seen[0] is not before and second.seen[0] is not first.seen[0]
    assert third.seen == []
    outcome = turn.outcome
    assert outcome.directive.value == "end_turn"
    assert (outcome.extra_turn, outcome.reason, outcome.turn_budget) == (True, "b", 4)


async def test_apply_with_no_policy_at_the_coordinate_leaves_the_turn() -> None:
    turn = _Turn()
    before = turn.outcome
    assert [e async for e in TurnPolicyRegistry([]).apply(turn)] == []
    assert turn.outcome is before
