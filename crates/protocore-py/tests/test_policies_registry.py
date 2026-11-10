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
