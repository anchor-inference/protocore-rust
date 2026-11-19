# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The keyword options of a model's validation and dump, on a host's subclass, against the pin.

``test_types_subclass_options_probe.py`` calls ``model_validate``,
``model_validate_json``, ``model_dump`` and ``model_dump_json`` of two native
models and of a subclass of each with a field of its own, with every option
Pydantic's methods take. The wheel answers each as the pin does, or refuses it
with a ``TypeError``: never validates as if an option were not given (``strict``,
``extra``, ``from_attributes``, ``by_alias``, ``by_name`` were taken and dropped
by the subclass's methods). A subclass refuses only what its native parent
refuses, and answers as the pin wherever the parent does.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_subclass_options_probe.py")
SUBCLASSES = {"SubMessage": "Message", "SubText": "TextBlock"}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def test_the_probe_asks_the_same_questions_of_both(answers) -> None:
    pin, wheel = answers
    assert sorted(pin) == sorted(wheel)
    assert len(pin) >= 700


def test_every_answer_is_the_pin_s_or_a_type_error(answers) -> None:
    pin, wheel = answers
    silent = {key: (pin[key], wheel[key]) for key in pin if wheel[key] != pin[key] and wheel[key] != ["TypeError"]}
    assert silent == {}


def test_a_subclass_answers_as_the_pin_wherever_its_parent_does(answers) -> None:
    pin, wheel = answers
    worse = []
    for key, answer in wheel.items():
        name, rest = key.split(".", 1)
        if name not in SUBCLASSES:
            continue
        parent = f"{SUBCLASSES[name]}.{rest}"
        if wheel[parent] == pin[parent] and answer != pin[key]:
            worse.append(key)
    assert worse == []


def test_an_option_that_asks_for_nothing_is_taken(answers) -> None:
    pin, wheel = answers
    taken = [key for key in wheel if key.split(".", 1)[0] in SUBCLASSES
             and (key.endswith("=None") or key.endswith(":strict=False") or key.endswith(":from_attributes=False"))]
    assert len(taken) >= 40
    assert [key for key in taken if wheel[key] != pin[key]] == []


def test_a_refused_option_names_itself() -> None:
    from protocore.contracts.types import Message

    class Sub(Message):
        extra_count: int = 0

    data = {"role": "user", "content_blocks": [], "extra_count": "5"}
    with pytest.raises(TypeError, match=r"Sub\.model_validate\(\) got an unexpected keyword argument 'strict'"):
        Sub.model_validate(data, strict=True)
    with pytest.raises(TypeError, match=r"Sub\.model_validate_json\(\) got an unexpected keyword argument 'extra'"):
        Sub.model_validate_json(json.dumps(data), extra="forbid")
    with pytest.raises(TypeError, match=r"BaseModel\.model_validate_json\(\) got an unexpected keyword argument 'from_attributes'"):
        Sub.model_validate_json(json.dumps(data), from_attributes=True)
    with pytest.raises(TypeError, match=r"BaseModel\.model_dump_json\(\) got an unexpected keyword argument 'mode'"):
        Sub.model_validate(data).model_dump_json(mode="json")
    assert Sub.model_validate(data, strict=None, by_alias=None).extra_count == 5
