# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a host's subclass of a native model meets, against the pin.

``test_types_subclass_tails_probe.py`` asks both implementations the same
questions: ``model_config`` of every model and of subclasses (Pydantic's
merge, a mapping of the class's own); the error of a subclass's constructor,
which names the subclass; a subclass's own ``@model_serializer`` over a model
whose pin declares one (``Message``, ``ToolResultBlock``, ``ToolResultImage``,
``TextBlock``), which replaces the parent's and whose handler writes every
field the options keep; and the ``info`` a subclass's validators and
serializers are handed (``mode``, ``context``, ``field_name``, ``data``,
``config``, the dump's options, the order of the calls). Every answer of the
wheel must be the pin's. What the wheel cannot answer is refused loudly and
tested below.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_subclass_tails_probe.py")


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
    assert sum(key.startswith("config:protocore.") for key in pin) >= 110


@pytest.mark.parametrize("group", ["config", "init", "validate", "validate-json", "ser", "info", "sinfo"])
def test_the_answers_are_the_pin_s(answers, group: str) -> None:
    pin, wheel = answers
    keys = [key for key in pin if key.split(":")[0] == group]
    assert keys
    wrong = {key: {"pin": pin[key], "wheel": wheel[key]} for key in keys if pin[key] != wheel[key]}
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


def test_data_before_a_field_s_type_is_refused_where_it_is_not_known() -> None:
    """``info.data`` of a validator that runs before a field's type, when a
    field before it was given: the native fields are validated together, so
    what the pin would hand is not known, and reading it says so."""
    from pydantic import field_validator

    from protocore._rs import UnbuiltError
    from protocore.contracts.types import ToolUseBlock

    seen = []

    class Watched(ToolUseBlock):
        @field_validator("name", mode="before")
        @classmethod
        def _before(cls, value, info):
            seen.append(info)
            return value

    Watched(tool_call_id="c", name="n", arguments_json="{}")
    (info,) = seen
    assert info.field_name == "name"
    with pytest.raises(UnbuiltError, match="ValidationInfo.data"):
        info.data
    with pytest.raises(UnbuiltError):
        repr(info)


def test_a_model_serializer_s_info_has_no_field_name() -> None:
    from pydantic import model_serializer

    from protocore.contracts.types import TextBlock

    seen = []

    class Dumped(TextBlock):
        @model_serializer(mode="wrap")
        def _whole(self, handler, info):
            seen.append(info)
            return handler(self)

    Dumped(text="t").model_dump(context={"k": 1})
    (info,) = seen
    with pytest.raises(AttributeError):
        info.field_name
    assert repr(info).startswith("SerializationInfo(include=None, exclude=None, context={'k': 1}, mode='python'")
