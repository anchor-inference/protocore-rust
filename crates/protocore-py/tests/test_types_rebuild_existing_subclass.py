# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A default assigned to an existing subclass's ``model_fields`` and rebuilt is the one its constructors fill in.

``test_types_rebuild_existing_subclass_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel: for a subclass
of ``LoopConstants`` (with and without fields of its own), of ``ConstantGroup``
and of ordinary native models, what the class and its parent answer before the
rebuild, after it, in a subclass of the subclass and once the default is set back.
"""
from __future__ import annotations

import json
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_rebuild_existing_subclass_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_the_new_default_after_the_rebuild(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["LoopConstants before"]["value"] == 200
    assert pin["LoopConstants assigned, not rebuilt"]["value"] == 200
    assert pin["LoopConstants after rebuild"]["value"] == 7
    assert pin["LoopConstants set back, not rebuilt"]["value"] == 7
    assert pin["LoopConstants after rebuild back"]["value"] == 200
    assert pin["LoopConstants parent"]["value"] == 200
    assert pin["ConstantGroup parent unchanged"]["value"] == ""


def test_a_rebuilt_subclass_of_loop_constants_fills_in_the_new_default() -> None:
    from protocore.contracts.runtime_constants import LoopConstants

    class Mine(LoopConstants):
        pass

    Mine.model_fields["max_turns_per_run"].default = 7
    assert Mine().max_turns_per_run == 200
    assert Mine.model_rebuild(force=True) is True
    assert Mine().max_turns_per_run == 7
    assert Mine.model_validate({}).max_turns_per_run == 7
    assert LoopConstants().max_turns_per_run == 200


def test_a_default_assigned_to_a_group_subclass_leaves_the_group_alone() -> None:
    from protocore._rs import UnbuiltError
    from protocore.contracts.config import ConstantGroup

    class Mine(ConstantGroup):
        pass

    Mine.model_fields["description"].default = "changed"
    try:
        assert ConstantGroup.model_fields["description"].default == ""
        assert ConstantGroup(key="k", owner="o").description == ""
        with pytest.raises(UnbuiltError, match="model_rebuild"):
            Mine.model_rebuild(force=True)
    finally:
        Mine.model_fields["description"].default = ""
