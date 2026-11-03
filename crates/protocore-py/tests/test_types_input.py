# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a native model takes as its input, against the pin.

Pydantic reads a model from a mapping or from an instance of its class. A
list, a tuple, text, a number, ``None`` or an object of another model is a
``model_type`` error, at the top and wherever a field declares a model.
``test_types_input_probe.py`` asks the pin and the wheel the same questions:

* the top-level matrix: ten models of every kind the base has (frozen, with
  mirrored fields, mutable, all fields optional, the 260-field constants, a
  Python subclass with a field of its own and one with none), thirty inputs
  each, ``model_validate``, ``model_validate_json`` and the constructor;
* the nested cases: every field of every model of the catalog that declares a
  model (alone, in a list or tuple, in a mapping, in a union), read off the
  pin's annotations, given nine kinds of wrong value through
  ``model_validate``, the constructor and JSON text.

Where the pin answers ``model_type`` the wheel's answer is the pin's, line by
line (type, location, message, context, the input handed back as itself); where
the pin accepts the wheel accepts; any other error of the pin is an error here.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_input_probe.py")

#: Models the wheel's hand-written classes (not the model base) read their own
#: way, and the answers that are not this test's concern.
HAND_WRITTEN = {"ConstantGroup"}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _run(tmp: Path, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers(tmp_path_factory) -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    tmp = tmp_path_factory.mktemp("input")
    cases = tmp / "cases.json"
    pin = _run(tmp, str(tree), str(cases))
    wheel = _run(tmp, "-", str(cases))
    return pin, wheel


def _strict(answer: list) -> bool:
    """Whether the answer is a refusal of the kind this test is about."""
    if answer[0] == "ValidationError":
        return bool(answer[2]) and all(line[0] == "model_type" for line in answer[2])
    return answer[0] == "VE" and bool(answer[1])


def _differences(pin: dict, wheel: dict, prefix: str) -> dict:
    wrong = {}
    for name, expected in pin.items():
        if not name.startswith(prefix):
            continue
        parts = name.split(".")
        if parts[1] in HAND_WRITTEN:
            continue
        got = wheel.get(name)
        if got == ["unbuilt"] or (prefix == "top." and len(parts) == 2):
            continue
        if prefix == "nested." and wheel.get(".".join(parts[:3])) == ["unbuilt"]:
            continue
        if _strict(expected):
            if got != expected:
                wrong[name] = {"pin": expected, "wheel": got}
        elif got is None or got[0] != expected[0] and not (expected[0] == "VE" and got[0] == "VE") \
                and not (expected[0] == "ValidationError" and got[0] == "ValidationError"):
            wrong[name] = {"pin": expected, "wheel": got}
    return wrong


def test_the_probe_asks_enough_of_both(answers) -> None:
    pin, wheel = answers
    # A model not built in this wheel is one line there and its questions on the pin.
    assert {n for n, a in wheel.items() if a != ["unbuilt"]} <= set(pin)
    assert not [n for n in pin if n not in wheel and wheel.get(".".join(n.split(".")[:3])) != ["unbuilt"]
                and wheel.get(".".join(n.split(".")[:2])) != ["unbuilt"]]
    tops = {n.split(".")[1] for n in pin if n.startswith("top.") and n.count(".") > 1}
    assert len(tops) >= 8
    assert sum(n.startswith("top.") for n in pin) > 600
    assert pin["_cases"] >= 50
    assert sum(1 for n, a in pin.items() if n.startswith("nested.") and _strict(a)) > 500


@pytest.mark.parametrize("model", [
    "TextBlock", "ToolCallRecord", "Message", "RunState", "LLMObservabilityContext", "LLMRequest",
    "LLMResponse", "ToolVisibilityPolicy", "ToolGroup", "LoopConstants",
])
def test_a_model_takes_a_mapping_or_an_instance_and_nothing_else(answers, model: str) -> None:
    pin, wheel = answers
    if wheel[f"top.{model}"] == ["unbuilt"]:
        pytest.skip(f"{model} is not built in this wheel")
    wrong = _differences(pin, wheel, f"top.{model}.")
    assert not wrong, json.dumps(wrong, indent=1, default=repr)[:6000]
    refused = [n for n, a in pin.items() if n.startswith(f"top.{model}.validate.") and _strict(a)]
    assert len(refused) >= 14, refused


def test_the_finding_cases_are_refused_as_the_pin_refuses_them(answers) -> None:
    pin, wheel = answers
    for model in ("LLMObservabilityContext", "ToolVisibilityPolicy"):
        if wheel[f"top.{model}"] == ["unbuilt"]:
            continue
        for label in ("list", "tuple", "list1", "list2", "str", "int", "none"):
            got = wheel[f"top.{model}.validate.{label}"]
            assert got[0] == "ValidationError" and got[1] == model, (model, label, got)
            [line] = got[2]
            assert line[0] == "model_type" and line[1] == []
            assert line[2] == f"Input should be a valid dictionary or instance of {model}"
            assert line[3] == {"class_name": model} and line[4] is True


@pytest.mark.parametrize("model", ["TextBlock", "Message", "LLMRequest", "RunState", "LoopConstants"])
def test_a_python_subclass_answers_as_a_pydantic_one(answers, model: str) -> None:
    pin, wheel = answers
    for variant in ("noted", "plain", "noted_json"):
        names = [n for n in pin if n.startswith(f"top.{model}.{variant}.") and _strict(pin[n])]
        assert names
        wrong = {n: {"pin": pin[n], "wheel": wheel[n]} for n in names if pin[n] != wheel[n]}
        assert not wrong, json.dumps(wrong, indent=1, default=repr)[:4000]


def test_json_text_that_is_not_an_object_is_refused_as_the_pin_refuses_it(answers) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith("top.") and ".json." in n and _strict(pin[n])]
    assert len(names) >= 30
    wrong = {n: {"pin": pin[n], "wheel": wheel[n]} for n in names if pin[n] != wheel[n]}
    assert not wrong, json.dumps(wrong, indent=1, default=repr)[:4000]
    assert pin["top.TextBlock.json.list"][2][0][2] == "Input should be an object"


def test_a_model_declared_in_a_field_is_checked_as_the_pin_checks_it(answers) -> None:
    pin, wheel = answers
    wrong = _differences(pin, wheel, "nested.")
    assert not wrong, f"{len(wrong)} differ\n" + json.dumps(dict(list(wrong.items())[:12]), indent=1, default=repr)[:6000]


def test_a_union_of_models_reports_every_member_as_the_pin_does(answers) -> None:
    pin, wheel = answers
    name = "nested.Message.content_blocks.list.validate"
    got = wheel[name]
    assert got == pin[name]
    assert [line[1] for line in got[1]] == [
        ["content_blocks", 0, member]
        for member in ("TextBlock", "ThinkingBlock", "ImageRefBlock", "ToolUseBlock", "ToolResultBlock")
    ]


def test_an_error_names_the_class_called_not_only_the_native_one() -> None:
    from protocore.contracts.types import TextBlock

    class Plain(TextBlock):
        pass

    class Noted(TextBlock):
        note: str = ""

    block = TextBlock(text="a")
    for cls in (Plain, Noted):
        with pytest.raises(Exception) as caught:
            cls.model_validate([])
        error = caught.value.errors()[0]
        assert caught.value.title == cls.__name__
        assert error["type"] == "model_type" and error["ctx"] == {"class_name": cls.__name__}
    # An instance of the parent is not an instance of the subclass.
    with pytest.raises(Exception) as caught:
        Plain.model_validate(block)
    assert caught.value.errors()[0]["type"] == "model_type"
    assert Plain.model_validate(Plain(text="b")).text == "b"
    assert TextBlock.model_validate(Plain(text="b")).text == "b"
