# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``PerIterationCompactionPolicy.coordinates`` is a class attribute, as the
pin declares it: a frozenset read off the class as well as off an instance."""
from __future__ import annotations

from protocore.contracts.turn_policy import TurnCoordinate
from protocore.runtime.turn_policies.compaction import PerIterationCompactionPolicy


def test_the_coordinates_are_a_frozenset_on_the_class() -> None:
    coordinates = PerIterationCompactionPolicy.coordinates
    assert type(coordinates) is frozenset
    assert coordinates == frozenset({TurnCoordinate.iteration_end})
    assert PerIterationCompactionPolicy.__dict__["coordinates"] is coordinates


def test_an_instance_reads_the_class_attribute() -> None:
    async def compact(engine, **kwargs):  # type: ignore[no-untyped-def]  # noqa: ARG001
        if False:
            yield None

    policy = PerIterationCompactionPolicy(compact=compact, protect_index=lambda h: 0, prompt_tokens=lambda e: 0)
    assert policy.coordinates is PerIterationCompactionPolicy.coordinates
