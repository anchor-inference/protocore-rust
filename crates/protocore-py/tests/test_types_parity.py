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


# ------------------------------------------- beyond dumps: pickle, iteration


@pytest.mark.parametrize("group", ["review.", "pickle.", "copy.", "metadata."])
def test_every_answer_of_a_group_is_the_pin_s(answers, group: str) -> None:
    pin, wheel = answers
    names = [n for n in pin if n.startswith(group)]
    assert len(names) >= {"review.": 70, "pickle.": 300, "copy.": 3, "metadata.": 40}[group]
    wrong = {n: {"pin": pin[n], "wheel": wheel.get(n)} for n in names if pin[n] != wheel.get(n)}
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


def test_pickle_keeps_the_record_and_the_classes_of_nested_values(answers) -> None:
    pin, wheel = answers
    for protocol in range(6):
        key = f"pickle.{protocol}.message_sub"
        assert pin[f"{key}.content_blocks.types"] == ["list", ["NotedText", "PlainSub"]]
        assert pin[f"{key}.eq"] is True
        for part in ("type", "eq", "fields_set", "unset", "note", "nested_fields_set", "content_blocks.types"):
            assert wheel[f"{key}.{part}"] == pin[f"{key}.{part}"], (protocol, part)
        assert wheel[f"pickle.{protocol}.validated.fields_set"] == pin[f"pickle.{protocol}.validated.fields_set"]


def test_the_pin_answers_from_its_own_tree(tmp_path) -> None:
    """Handed a tree that is not the pin, the probe refuses rather than ask the
    wheel twice."""
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), str(tmp_path)], capture_output=True, text=True, env=env)
    assert out.returncode != 0
    assert "was not imported from" in out.stderr


def test_the_computed_fields_the_base_knows_are_the_pin_s() -> None:
    """``Message.origin`` is the pin's only computed field; the base's table
    (``model_meta.rs``) leaves it out of ``round_trip`` dumps and puts it
    last in ``repr``. Every model of the pin's contracts is asked."""
    tree = _pinned_tree()
    script = (
        "import sys, importlib, pkgutil, inspect, json; sys.path.insert(0, sys.argv[1]);"
        "import pydantic, protocore.contracts as c; found = {}\n"
        "for info in pkgutil.walk_packages(c.__path__, 'protocore.contracts.'):\n"
        "    mod = importlib.import_module(info.name)\n"
        "    for name, cls in vars(mod).items():\n"
        "        if inspect.isclass(cls) and issubclass(cls, pydantic.BaseModel) and cls.model_computed_fields:\n"
        "            found[cls.__name__] = list(cls.model_computed_fields)\n"
        "print(json.dumps(found, sort_keys=True))"
    )
    out = subprocess.run([sys.executable, "-P", "-c", script, str(tree)], capture_output=True, text=True,
                         env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert out.returncode == 0, out.stderr[-3000:]
    assert json.loads(out.stdout) == {"Message": ["origin"]}


def test_setstate_on_a_native_model_is_refused_loudly() -> None:
    from protocore.contracts.types import TextBlock

    block = TextBlock(text="a")
    with pytest.raises(TypeError, match="__setstate__"):
        block.__setstate__(block.__getstate__())


def test_a_selection_into_metadata_that_is_not_data_is_refused_loudly() -> None:
    from protocore.contracts.types import Message

    message = Message(role="user", metadata={"k": b"x", "j": 1})
    with pytest.raises(TypeError, match="not JSON data"):
        message.model_dump(include={"metadata": {"j"}})
    assert message.model_dump(include={"metadata"})["metadata"] == {"k": b"x", "j": 1}


def test_deleting_a_field_of_a_native_model() -> None:
    """A frozen model refuses as Pydantic does (``frozen_instance``); a mutable
    one (``RunState``) loses the field from the instance as Pydantic's does
    (``test_types_mutable_delete`` asks the pin the rest)."""
    import pydantic
    from protocore.contracts.types import RunState, TextBlock

    with pytest.raises(pydantic.ValidationError, match="frozen"):
        del TextBlock(text="a").text
    state = RunState(run_id="r", tenant_id="t", status="running")
    del state.current_turn
    with pytest.raises(AttributeError, match="current_turn"):
        state.current_turn
    assert "current_turn" not in state.model_dump()
    state.current_turn = 4
    assert state.model_dump()["current_turn"] == 4


def test_an_in_place_change_of_metadata_reaches_every_native_reader() -> None:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import Message, TextBlock, message_image_refs
    from protocore.runtime.context.compaction import TokenEstimator

    rc = LoopConstants()
    message = Message(role="user", content_blocks=[TextBlock(text="hello")])
    before = TokenEstimator().estimate_message(message, rc)
    message.metadata["protocore.image_refs"] = [{"blob_ref": "b1", "media_type": "image/png"}]
    assert len(message_image_refs(message)) == 1
    assert TokenEstimator().estimate_message(message, rc) > before
    del message.metadata["protocore.image_refs"]
    assert len(message_image_refs(message)) == 0
    assert TokenEstimator().estimate_message(message, rc) == before
