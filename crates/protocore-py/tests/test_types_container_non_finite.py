# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``NaN`` and ``Infinity`` inside a field that holds data, against the pin.

A document is JSON and has no such number, so a model whose fields live in one
once turned a non-finite float into ``null`` without a word. The pin keeps it in
a ``dict[str, Any]`` or a list of floats, refuses it where a validator canonicalises
the field through JSON (``RequirementsManifest.requirements``,
``EvidenceRecord.metadata``), and a mutable model (``RetryBudgetState``) keeps a
non-finite number it was handed or assigned across every read, dump and copy.

For every field of every catalogued model that holds a container or ``Any``, the
pin and the wheel are given the values through the constructor, ``model_validate``
and ``model_validate_json`` (the text carrying the ``NaN`` token as Python writes
it), and asked what the field holds, how the model dumps, compares, copies,
pickles and reads its own dump back. They answer alike: the value held or the
error's type, count and location.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import copy, importlib, json, pickle, re, sys
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])
    import pydantic_core
    catalog = open(sys.argv[2]).read()
    nan, inf = float("nan"), float("inf")
    out = {}

    def fill(info):
        t = str(info.annotation)
        if "str" in t and not any(k in t for k in ("dict", "list", "Mapping")):
            return "x"
        if t == "int":
            return 1
        if "float" in t and not any(k in t for k in ("dict", "list")):
            return 1.0
        if t.startswith("dict") or "Mapping" in t:
            return {}
        if t.startswith(("list", "tuple", "Sequence")):
            return []
        return None

    def safe(f):
        try:
            return ["ok", repr(f())]
        except pydantic_core.ValidationError as e:
            return ["VE", e.error_count(), [[x["type"], list(x["loc"])] for x in e.errors()]]
        except Exception as e:
            return [type(e).__name__, str(e)[:60]]

    for name, mod in re.findall(r'ModelSpec \\{\\n\\s+name: "(\\w+)",\\n\\s+module: "([\\w.]+)"', catalog):
        try:
            cls = getattr(importlib.import_module(mod), name)
            fields = cls.model_fields
        except Exception:
            continue
        data = {f: fill(i) for f, i in fields.items() if i.is_required()}
        try:
            cls.model_validate(data)
        except Exception:
            continue
        for field, info in fields.items():
            t = str(info.annotation)
            if not any(k in t for k in ("Any", "dict", "Mapping", "list", "tuple", "Sequence")):
                continue
            for label, value in (("dict", {"a": nan, "b": [1, inf]}), ("list", [nan, 1.0]), ("deep", {"a": [1, {"b": -inf}]})):
                payload = {**data, field: value}
                key = f"{name}.{field}.{label}"
                out[key + ".ctor"] = safe(lambda: getattr(cls(**payload), field))
                out[key + ".validate"] = safe(lambda: getattr(cls.model_validate(payload), field))
                out[key + ".json"] = safe(lambda: getattr(cls.model_validate_json(json.dumps(payload)), field))
                try:
                    m = cls.model_validate(payload)
                except Exception:
                    continue
                out[key + ".dump"] = safe(lambda: m.model_dump()[field])
                out[key + ".dump_json_mode"] = safe(lambda: m.model_dump(mode="json")[field])
                out[key + ".dump_text"] = safe(lambda: json.loads(m.model_dump_json())[field])
                out[key + ".eq"] = safe(lambda: m == cls.model_validate(payload))
                out[key + ".copy"] = safe(lambda: getattr(m.model_copy(), field))
                out[key + ".pickle"] = safe(lambda: getattr(pickle.loads(pickle.dumps(m)), field))
                out[key + ".again"] = safe(lambda: getattr(cls.model_validate(m.model_dump()), field))
                out[key + ".read_then_dump"] = safe(lambda: (getattr(m, field), m.model_dump()[field])[1])

    from protocore.contracts.evidence import EvidenceRecord, RequirementsManifest
    origin = {"run_id": "r1", "root_run_id": "r0", "depth": 1, "parent_run_id": "r0", "subagent_id": "s"}
    for token in ("NaN", "Infinity", "-Infinity"):
        text = '{"record_id":"e1","origin":' + json.dumps(origin) + ',"producer_id":"p","producer_revision":"1","subject_id":"s","subject_reference":"x","digest":"d","observed_at":"2026-01-02T03:04:05Z","metadata":{"a":[' + token + ']}}'
        out["evidence.json." + token] = safe(lambda: EvidenceRecord.model_validate_json(text).metadata)
    out["requirements.json"] = safe(lambda: RequirementsManifest.model_validate_json('{"revision":"1","requirements":{"a":[1,NaN]}}').requirements)
    for label, value in {"nan": {"a": nan}, "nested": {"a": [1, {"b": inf}]}, "int_key": {1: "a"}, "set": {"a": {1}},
                         "object": {"a": object}, "tuple_key": {(1, 2): 1}, "list": [1], "none": None, "bytes": {"a": b"x"},
                         "number_key_nested": {"a": {2: 1}}, "tuple": {"a": (1, nan)}}.items():
        out["requirements.ctor." + label] = safe(lambda: RequirementsManifest(revision="1", requirements=value).requirements)
        out["requirements.validate." + label] = safe(lambda: RequirementsManifest.model_validate({"revision": "1", "requirements": value}).requirements)

    from protocore.contracts.resilience import RetryBudgetState as B
    def budget(kw):
        for how, make in (("full", lambda: B.full(**kw)), ("ctor", lambda: B(tokens=1.0, **kw)), ("validate", lambda: B.model_validate({"tokens": 1.0, **kw}))):
            out[f"budget.{how}.{kw['max_tokens']}.{kw['token_ratio']}.{kw['suppress_below_ratio']}"] = safe(lambda: (lambda b: (b.tokens, b.max_tokens, b.token_ratio, b.model_dump(), b.suppress_threshold, b.should_suppress_retry()))(make()))
    budget(dict(max_tokens=inf, token_ratio=0.1, suppress_below_ratio=0.5))
    budget(dict(max_tokens=1.0, token_ratio=inf, suppress_below_ratio=0.5))
    budget(dict(max_tokens=nan, token_ratio=0.1, suppress_below_ratio=0.5))
    budget(dict(max_tokens=1.0, token_ratio=0.1, suppress_below_ratio=inf))
    budget(dict(max_tokens=-inf, token_ratio=0.1, suppress_below_ratio=0.5))
    b = B(tokens=1.0, max_tokens=inf, token_ratio=0.1, suppress_below_ratio=0.5)
    steps = [("read", lambda: (b.tokens, b.max_tokens)), ("dump", b.model_dump), ("mode_json", lambda: b.model_dump(mode="json")),
             ("text", b.model_dump_json), ("eq", lambda: b == B(tokens=1.0, max_tokens=inf, token_ratio=0.1, suppress_below_ratio=0.5)),
             ("repr", lambda: repr(b)), ("copy", lambda: b.model_copy().max_tokens), ("deepcopy", lambda: copy.deepcopy(b).max_tokens),
             ("pickle", lambda: pickle.loads(pickle.dumps(b)).max_tokens), ("deposit", lambda: (b.deposit_success(), b.tokens, b.model_dump())),
             ("consume", lambda: (b.consume_retry(), b.tokens, b.model_dump()))]
    for label, step in steps:
        out["budget.inf." + label] = safe(step)
    c = B.full(max_tokens=10.0, token_ratio=1.0, suppress_below_ratio=0.5)
    def assign(field, value):
        def go():
            setattr(c, field, value)
            return (getattr(c, field), c.model_dump(), c.model_dump_json(), c.suppress_threshold, c.should_suppress_retry())
        return go
    for label, field, value in (("max_inf", "max_tokens", inf), ("tokens_inf", "tokens", inf), ("ratio_nan", "token_ratio", nan), ("max_back", "max_tokens", 5.0)):
        out["budget.assign." + label] = safe(assign(field, value))

    # The five fields the pin refuses a non-finite float in: its field type is judged first, then the walk
    # (a stack: the last child of a container is met first), and the message names what it found.
    from protocore.contracts import types as T
    class F(float):
        pass
    deep = cur = {}
    for _ in range(205):
        cur["k"] = {}
        cur = cur["k"]
    cur["x"] = nan
    shallow = cur = {}
    for _ in range(150):
        cur["k"] = {}
        cur = cur["k"]
    cur["x"] = nan
    values = {"nan": {"a": nan}, "nested": {"a": [1, {"b": inf}]}, "two": {"b": inf, "a": nan}, "two_list": {"a": [nan, inf], "b": [-inf]},
              "tuple": {"a": (1, nan)}, "subclass": {"a": F("nan")}, "deep": deep, "deep150": shallow, "int_key": {1: nan}, "int_key_ok": {1: 1.0},
              "nested_int_key": {"a": {2: nan}}, "str": "x", "none": None, "list": [nan], "proxy": __import__("types").MappingProxyType({"a": nan}), "finite": {"a": [1.5, {"b": True}]}, "set": {"a": {1.5}}, "bigint": {"a": 10**400}}
    specs = [("ToolResultImage", "metadata", dict(data="aGk=", mime_type="image/png")), ("ToolResultBlock", "metadata", dict(tool_call_id="c", content="x")),
             ("Message", "metadata", dict(role="user")), ("ToolResult", "ui_payload", dict(tool_call_id="c", content="x")), ("Event", "payload", dict(run_id="r", name="n"))]
    for model, field, base in specs:
        cls = getattr(T, model)
        for label, value in values.items():
            key = f"finite.{model}.{field}.{label}"
            out[key + ".ctor"] = safe(lambda: getattr(cls(**base, **{field: value}), field))
            out[key + ".validate"] = safe(lambda: getattr(cls.model_validate({**base, field: value}), field))
            out[key + ".extra_error"] = safe(lambda: cls(**{field: value}))
        for token, text in (("NaN", "NaN"), ("Infinity", "Infinity"), ("nested", '{"a":[1,-Infinity]}')):
            body = text if text.startswith("{") else '{"a":' + text + "}"
            full = json.dumps(base)[:-1] + ', "' + field + '": ' + body + "}"
            out[f"finite.{model}.{field}.json_{token}"] = safe(lambda: cls.model_validate_json(full))
    print(json.dumps(out))
    """
)

CATALOG = Path(__file__).resolve().parents[1] / "src" / "types" / "model_catalog.rs"


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _ask(tree: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", SCRIPT, tree, str(CATALOG)], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask(str(_pinned_tree())), _ask("-")


def test_the_probe_asks_enough(answers) -> None:
    pin, wheel = answers
    assert len(pin) >= 800
    assert sorted(pin) == sorted(wheel)
    assert any(row[0] == "VE" for key, row in pin.items() if key.startswith("requirements.json"))
    assert any(row[0] == "ok" and "nan" in row[1] for key, row in pin.items() if key.endswith(".dump"))


def _wrong_shape(row) -> bool:
    """A value of the wrong shape for the field (a mapping for a list of text):
    both refuse it, and which errors the pin lists for it is not what is asked
    here (the field typing is covered by ``test_types_parity``)."""
    return row[0] == "VE" and any(kind != "value_error" for kind, _ in row[2])


def test_every_container_field_answers_as_the_pin(answers) -> None:
    pin, wheel = answers
    asked = {k for k in pin if not _wrong_shape(pin[k])}
    assert len(asked) >= 400
    for key in pin:
        if _wrong_shape(pin[key]):
            assert wheel[key][0] == "VE", key
    wrong = {k: {"pin": pin[k], "wheel": wheel.get(k)} for k in asked if pin[k] != wheel.get(k)}
    assert not wrong, f"{len(wrong)} differ\n" + json.dumps(dict(list(wrong.items())[:6]), indent=1)[:5000]


@pytest.mark.parametrize("token", ["NaN", "Infinity", "-Infinity"])
def test_a_non_finite_token_in_json_text_is_refused_by_the_canonical_fields(token: str) -> None:
    from pydantic import ValidationError

    from protocore.contracts.evidence import EvidenceRecord

    origin = {"run_id": "r1", "root_run_id": "r0", "depth": 1, "parent_run_id": "r0", "subagent_id": "s"}
    text = (
        '{"record_id":"e1","origin":' + json.dumps(origin) + ',"producer_id":"p","producer_revision":"1",'
        '"subject_id":"s","subject_reference":"x","digest":"d","observed_at":"2026-01-02T03:04:05Z",'
        '"metadata":{"a":' + token + "}}"
    )
    with pytest.raises(ValidationError) as caught:
        EvidenceRecord.model_validate_json(text)
    assert caught.value.error_count() == 1
    assert caught.value.errors()[0]["type"] == "value_error"
    assert caught.value.errors()[0]["loc"] == ("metadata",)
