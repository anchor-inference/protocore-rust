# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Dumps, copies, hashing, construction and Python subclasses against the pin.

``test_types_parity_probe.py`` asks the same questions of both implementations:
every ``model_dump`` / ``model_dump_json`` keyword (``exclude_unset``,
``exclude_defaults``, ``exclude_none``, ``include``, ``exclude``) on blocks,
``Message``, a record, ``LLMRequest`` and ``LoopConstants``; shallow and deep
``model_copy``; ``hash``; ``model_construct``; and subclasses that declare
fields of their own, written against the pin as plain Pydantic models. Each
answer of the wheel must be the pin's. Where the native base refuses what the
pin does, the refusal is loud and tested below.
"""
from __future__ import annotations

import datetime
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_parity_probe.py")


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
    assert len(pin) > 250


@pytest.mark.parametrize("model", ["text", "use", "result", "message", "validated", "record", "request", "rc"])
def test_dump_keywords_answer_as_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith((f"{model}.dump.", f"{model}.json."))]
    assert len(names) >= 10
    wrong = {n: {"pin": pin[n], "wheel": wheel.get(n)} for n in names if pin[n] != wheel.get(n)}
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


@pytest.mark.parametrize("model", ["text", "use", "result", "message", "validated", "record", "request", "rc"])
def test_copies_are_shallow_unless_deep_as_in_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith(f"{model}.copy.")]
    assert names
    wrong = {n: {"pin": pin[n], "wheel": wheel.get(n)} for n in names if pin[n] != wheel.get(n)}
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


def test_hash_follows_the_pin_including_unhashable_dict_fields(answers) -> None:
    pin, wheel = answers
    names = [n for n in pin if ".hash" in n]
    assert pin["message.hash"] == ["raised", "TypeError"]
    assert pin["result.hash"] == ["raised", "TypeError"]
    assert {n: wheel[n] for n in names} == {n: pin[n] for n in names}


def test_model_construct_answers_as_the_pin(answers) -> None:
    pin, wheel = answers
    names = [n for n in pin if ".construct" in n]
    assert len(names) >= 15
    assert {n: wheel[n] for n in names} == {n: pin[n] for n in names}


@pytest.mark.parametrize("case", [
    "sub.eq_base", "sub.eq_plain_sub_base", "sub.eq_self", "sub.eq_diff_note",
    "sub.hash", "sub.hash_plain", "sub.in_set",
    "sub.copy", "sub.deepcopy", "sub.deepcopy_plain", "sub.model_copy", "sub.model_copy_deep",
    "sub.in_message.type", "sub.in_message.same", "sub.in_message.dump", "sub.in_message.validate",
    "sub.in_message.plain_sub", "sub.in_request",
    "sub.fields_set", "sub.fields_set_default", "sub.dump", "sub.json", "sub.dump.exclude_defaults",
    "sub.dump.exclude_unset", "sub.validate", "sub.validate_json", "sub.fields", "sub.set_frozen", "sub.bad_note",
    "sub.schema_props", "sub.isinstance", "sub.kind",
    "sub2.dump", "sub2.fields_set", "sub2.eq_base", "sub2.hash", "sub2.deepcopy", "sub2.copy_shares_tags",
    "sub2.exclude_defaults", "sub2.exclude_none", "sub2.include", "sub2.construct", "sub2.construct.dump_unset",
])
def test_a_python_subclass_with_fields_answers_as_a_pydantic_one(answers, case: str) -> None:
    pin, wheel = answers
    assert wheel[case] == pin[case]


def test_every_case_of_the_probe_matches(answers) -> None:
    pin, wheel = answers
    wrong = sorted(n for n in pin if pin[n] != wheel.get(n))
    assert not wrong, wrong


# --------------------------------------------------- where the base refuses


def test_model_construct_without_a_required_field_is_refused_loudly() -> None:
    from protocore.contracts.types import ToolCallRecord

    with pytest.raises(TypeError, match="model_construct"):
        ToolCallRecord.model_construct(tool_call_id="r")


def test_model_construct_with_a_value_the_field_converts_is_refused_loudly() -> None:
    from protocore.contracts.types import Message

    with pytest.raises(TypeError, match="created_at"):
        Message.model_construct(role="user", created_at="2026-01-02T03:04:05Z")
    stamp = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.timezone.utc)
    assert Message.model_construct(role="user", created_at=stamp).created_at == stamp
