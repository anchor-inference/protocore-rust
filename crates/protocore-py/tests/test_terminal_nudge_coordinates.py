# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``TerminalNudgePolicy.coordinates`` is a class attribute, as the pin
declares it: a frozenset read off the class as well as off an instance."""
from __future__ import annotations

from protocore.contracts.turn_policy import TurnCoordinate
from protocore.runtime.turn_policies.terminal_nudge import TerminalNudgePolicy


def test_the_coordinates_are_a_frozenset_on_the_class() -> None:
    coordinates = TerminalNudgePolicy.coordinates
    assert type(coordinates) is frozenset
    assert coordinates == frozenset({TurnCoordinate.turn_start, TurnCoordinate.finish_nudge})
    assert TerminalNudgePolicy.__dict__["coordinates"] is coordinates
    assert TerminalNudgePolicy.coordinates is coordinates
