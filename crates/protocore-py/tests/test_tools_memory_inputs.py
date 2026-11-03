# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``RememberInput`` and ``RecallInput`` as the facade publishes them, against the pin.

A host extends both with fields of its own (a tag a write policy reads, a
filter a store applies), so the native classes are asked what a host's
subclass asks of the pin's Pydantic models: validation, the ``kind``
coalescing, dumps, ``model_fields_set``, the JSON schema a tool definition is
built from, equality, hashing and copies. The pin answers in a child
interpreter with the pinned checkout first on ``sys.path``.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = r'''
import copy, json, sys, warnings
warnings.simplefilter("ignore")
if len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
import pydantic
from protocore.tools.memory import RecallInput, RememberInput


class TaggedRememberInput(RememberInput):
    tags: tuple[str, ...] = ()


class TopicRecallInput(RecallInput):
    topic: str | None = None


def call(fn):
    try:
        value = fn()
    except Exception as exc:
        return ["raised", type(exc).__name__]
    return json.loads(json.dumps(value, default=repr))


out = {}
for name, kind, data in [
    ("remember", RememberInput, {"text": "fact", "kind": "  "}),
    ("remember_scoped", RememberInput, {"text": "fact", "kind": "Decision", "scope": "user", "scope_key": "u1"}),
    ("tagged", TaggedRememberInput, {"text": "fact", "tags": ["a", "b"]}),
    ("recall", RecallInput, {"query": "q", "kind": ""}),
    ("topic", TopicRecallInput, {"query": "q", "topic": "billing", "limit": 3}),
]:
    out[f"{name}.dump"] = call(lambda: kind(**data).model_dump())
    out[f"{name}.json"] = call(lambda: kind(**data).model_dump_json())
    out[f"{name}.unset"] = call(lambda: kind(**data).model_dump(exclude_unset=True))
    out[f"{name}.defaults"] = call(lambda: kind(**data).model_dump(exclude_defaults=True))
    out[f"{name}.fields_set"] = call(lambda: sorted(kind(**data).model_fields_set))
    out[f"{name}.validate"] = call(lambda: kind.model_validate(data).model_dump())
    out[f"{name}.validate_json"] = call(lambda: kind.model_validate_json(json.dumps(data)).model_dump())
    out[f"{name}.type"] = call(lambda: type(kind.model_validate(data)).__name__)
    out[f"{name}.eq"] = call(lambda: kind(**data) == kind(**data))
    out[f"{name}.hash"] = call(lambda: hash(kind(**data)) == hash(kind(**data)))
    out[f"{name}.copy"] = call(lambda: [type(copy.deepcopy(kind(**data))).__name__,
                                        copy.deepcopy(kind(**data)).model_dump()])
    out[f"{name}.model_copy"] = call(lambda: [type(kind(**data).model_copy()).__name__,
                                              kind(**data).model_copy() == kind(**data)])
    out[f"{name}.schema"] = call(lambda: kind.model_json_schema())
    out[f"{name}.fields"] = call(lambda: list(kind.model_fields))
    out[f"{name}.frozen"] = call(lambda: setattr(kind(**data), "query" if "query" in data else "text", "x"))
out["tagged.eq_base"] = call(lambda: TaggedRememberInput(text="f") == RememberInput(text="f"))
out["tagged.subclass"] = call(lambda: issubclass(TaggedRememberInput, RememberInput))
out["remember.extra"] = call(lambda: RememberInput(text="f", bogus=1))
out["tagged.extra"] = call(lambda: TaggedRememberInput(text="f", bogus=1))
out["remember.empty"] = call(lambda: RememberInput(text=""))
out["recall.limit"] = call(lambda: RecallInput(limit=0))
out["topic.limit"] = call(lambda: TopicRecallInput(limit=99))
out["tagged.bad_tags"] = call(lambda: TaggedRememberInput(text="f", tags=3))
out["remember.long_kind"] = call(lambda: RememberInput(text="f", kind="k" * 65))
print(json.dumps(out, sort_keys=True))
'''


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
    out = subprocess.run([sys.executable, "-P", "-c", PROBE, *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def test_the_facade_publishes_the_native_classes() -> None:
    from protocore import _rs
    from protocore.tools import memory

    assert memory.RememberInput is _rs.tools.memory.RememberInput
    assert memory.RecallInput is _rs.tools.memory.RecallInput


@pytest.mark.parametrize("model", ["remember", "remember_scoped", "tagged", "recall", "topic"])
def test_inputs_and_host_subclasses_answer_as_the_pin(answers, model: str) -> None:
    pin, wheel = answers
    names = [name for name in pin if name.startswith(f"{model}.")]
    assert len(names) >= 15
    wrong = {name: {"pin": pin[name], "wheel": wheel.get(name)} for name in names if pin[name] != wheel.get(name)}
    assert not wrong, json.dumps(wrong, indent=1)[:6000]


def test_every_answer_matches(answers) -> None:
    pin, wheel = answers
    assert sorted(pin) == sorted(wheel)
    assert [name for name in pin if pin[name] != wheel[name]] == []
