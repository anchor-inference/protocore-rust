# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The model base and the model catalog against the pin's own Pydantic classes.

The pin's answers are computed in a child interpreter (this one, with the
pinned checkout first on ``sys.path`` and no bytecode written), because the
pin's package is also called ``protocore``. ``PROTOCORE_PINNED_TREE`` names the
checkout (the gate sets it); otherwise the one under ``export/pinned/``.
"""
from __future__ import annotations

import copy
import json
import os
import subprocess
import sys
from pathlib import Path

import pydantic
import pytest

from protocore import _rs

PROBE = _rs._ModelProbe


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


PIN_SIDE = r"""
import dataclasses, json, sys, warnings
warnings.simplefilter("ignore")


def constraint(m):
    pairs = ([(f.name, getattr(m, f.name)) for f in dataclasses.fields(m)] if dataclasses.is_dataclass(m)
             else sorted(vars(m).items()))
    return [type(m).__name__, pairs]


sys.path.insert(0, sys.argv[1])
import importlib, pydantic
from pathlib import Path
root = Path(sys.argv[1])
models = {}
for path in sorted((root / "protocore").rglob("*.py")):
    parts = list(path.relative_to(root).with_suffix("").parts)
    if parts[-1] == "__init__":
        parts = parts[:-1]
    module = importlib.import_module(".".join(parts))
    for name, obj in vars(module).items():
        if (isinstance(obj, type) and issubclass(obj, pydantic.BaseModel) and obj is not pydantic.BaseModel
                and obj.__module__ == module.__name__ and obj.__qualname__ == name):
            try:
                schema = obj.model_json_schema()
            except pydantic.errors.PydanticInvalidForJsonSchema as exc:
                schema = {"error": str(exc).split("\n")[0]}
            fields = {f: {"required": i.is_required(), "description": i.description,
                          "annotation": repr(i.annotation), "metadata": [constraint(m) for m in i.metadata],
                          "default": repr(i.default)}
                      for f, i in obj.model_fields.items()}
            models[name] = {"schema": schema, "fields": fields}
from protocore.contracts.types import ToolCallRecord as R
r = R(tool_call_id="a", name="Read", arguments_json="{}", success=True)
probe = {
    "dump": r.model_dump(), "json": r.model_dump_json(),
    "exclude_defaults": r.model_dump(exclude_defaults=True),
    "exclude_unset": r.model_dump(exclude_unset=True),
    "include": r.model_dump(include={"name", "success"}),
    "exclude": r.model_dump(exclude={"arguments_json"}),
    "copy": r.model_copy(update={"duration_ms": 5}).model_dump(),
    "repr": repr(r), "str": str(r),
    "fields_set": sorted(r.model_fields_set),
    "validated": R.model_validate({"tool_call_id": "b", "name": "n", "arguments_json": "", "success": False,
                                   "error": "e"}).model_dump(),
    "from_json": R.model_validate_json('{"tool_call_id":"c","name":"n","arguments_json":"x","success":true}').model_dump(),
}
print(json.dumps({"models": models, "probe": probe}, default=repr))
"""


@pytest.fixture(scope="module")
def pin() -> dict:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", PIN_SIDE, str(tree)], capture_output=True, text=True,
                         env=env, check=True)
    return json.loads(out.stdout)


def _record(**kw):
    base = {"tool_call_id": "a", "name": "Read", "arguments_json": "{}", "success": True}
    return PROBE(**{**base, **kw})


# --------------------------------------------------------------- the catalog


def test_every_model_of_the_pin_is_in_the_catalog(pin) -> None:
    missing = [name for name in pin["models"] if not _has(name)]
    assert missing == []


def _constraint(m) -> list:
    import dataclasses

    pairs = ([(f.name, getattr(m, f.name)) for f in dataclasses.fields(m)] if dataclasses.is_dataclass(m)
             else sorted(vars(m).items()))
    return [type(m).__name__, pairs]


def _has(name: str) -> bool:
    try:
        _rs._catalog_model_fields(name)
    except KeyError:
        return False
    return True


def test_every_json_schema_is_the_pins(pin) -> None:
    different = []
    for name, model in sorted(pin["models"].items()):
        if "error" in model["schema"]:
            with pytest.raises(pydantic.errors.PydanticInvalidForJsonSchema):
                _rs._catalog_json_schema(name)
            continue
        if _rs._catalog_json_schema(name) != model["schema"]:
            different.append(name)
    assert different == []


def test_every_field_declaration_is_the_pins(pin) -> None:
    different = []
    for name, model in sorted(pin["models"].items()):
        fields = _rs._catalog_model_fields(name)
        if list(fields) != list(model["fields"]):
            different.append(f"{name}: order or names")
            continue
        for field, want in model["fields"].items():
            got = fields[field]
            # Constraints compare by value: typing caches Annotated[float, Gt(0)]
            # and Annotated[float, Gt(0.0)] as one object, so a repr may show
            # either spelling of an equal bound.
            seen = {"required": got.is_required(), "description": got.description,
                    "metadata": json.loads(json.dumps([_constraint(m) for m in got.rebuild_annotation().__metadata__]))
                    if want["metadata"] else []}
            expected = {k: want[k] for k in ("required", "description", "metadata")}
            if seen != expected:
                different.append(f"{name}.{field}: {seen} != {expected}")
    assert different == []


def test_loop_constants_is_in_the_catalog(pin) -> None:
    assert _rs._catalog_json_schema("LoopConstants") == pin["models"]["LoopConstants"]["schema"]
    assert list(_rs._catalog_model_fields("LoopConstants")) == list(pin["models"]["LoopConstants"]["fields"])


# ------------------------------------------------------------ the model base


def test_dump_copy_and_keywords_answer_as_the_pin(pin) -> None:
    want = pin["probe"]
    r = _record()
    assert r.model_dump() == want["dump"]
    assert r.model_dump_json() == want["json"]
    assert r.model_dump(exclude_defaults=True) == want["exclude_defaults"]
    assert r.model_dump(exclude_unset=True) == want["exclude_unset"]
    assert r.model_dump(include={"name", "success"}) == want["include"]
    assert r.model_dump(exclude={"arguments_json"}) == want["exclude"]
    assert r.model_copy(update={"duration_ms": 5}).model_dump() == want["copy"]
    assert repr(r) == want["repr"]
    assert str(r) == want["str"]


def test_validation(pin) -> None:
    want = pin["probe"]
    assert PROBE.model_validate({"tool_call_id": "b", "name": "n", "arguments_json": "", "success": False,
                                 "error": "e"}).model_dump() == want["validated"]
    assert PROBE.model_validate_json(
        '{"tool_call_id":"c","name":"n","arguments_json":"x","success":true}'
    ).model_dump() == want["from_json"]
    with pytest.raises(pydantic.ValidationError):
        PROBE(name="only")
    with pytest.raises(pydantic.ValidationError):
        PROBE.model_validate({"tool_call_id": 1, "name": "n", "arguments_json": "", "success": "maybe"})


def test_frozen_equality_hash_copy_pickle() -> None:
    r = _record()
    with pytest.raises(pydantic.ValidationError):
        r.name = "other"
    assert r == _record()
    assert r != _record(duration_ms=1)
    assert hash(r) == hash(_record())
    assert copy.copy(r) == r
    assert copy.deepcopy(r) == r
    # The probe is published under a private name, so pickle cannot look its
    # class up by name; the reduction itself is what a real model pickles by.
    rebuild, args = r.__reduce__()
    assert rebuild(*args) == r


def test_class_level_answers(pin) -> None:
    assert list(PROBE.model_fields) == list(pin["models"]["ToolCallRecord"]["fields"])
    assert PROBE.model_json_schema() == pin["models"]["ToolCallRecord"]["schema"]
    assert PROBE.model_fields["duration_ms"].default == 0
    assert PROBE.model_fields["tool_call_id"].is_required()


def test_every_annotation_resolves_to_the_pins(pin) -> None:
    """A field's annotation is the pin's type, or names a class that is still a stand-in."""
    different, through_stand_ins = [], 0
    for name, model in sorted(pin["models"].items()):
        fields = _rs._catalog_model_fields(name)
        for field, want in model["fields"].items():
            got = repr(fields[field].annotation)
            if got == want["annotation"]:
                continue
            if "<unbuilt " in got:
                through_stand_ins += 1
                continue
            different.append(f"{name}.{field}: {got} != {want['annotation']}")
    assert different == []
    assert through_stand_ins < 100, "most annotations should resolve without a stand-in"


# ------------------------------------------- reads, host fields, subclasses, copies

PIN_CONFIG = r"""
import json, sys
sys.path.insert(0, sys.argv[1])
import pydantic
from protocore.contracts.config import _Invariant, GroupInvariant
from protocore.contracts.runtime_constants import LoopConstants

def pred(values):
    return True

inv = GroupInvariant(key="k", fields=("a", "b"), message="m", predicate=pred)
out = {
    "predicate_kept": inv.predicate is pred,
    "dump": inv.model_dump(),
    "dump_types": {k: type(v).__name__ for k, v in inv.model_dump().items()},
    "dump_json": inv.model_dump_json(),
    "dict_keys": list(vars(inv)),
    "subclass": issubclass(GroupInvariant, _Invariant),
    "default_predicate": GroupInvariant(key="k", fields=("a", "b"), message="m").predicate,
}
try:
    GroupInvariant(key="k", fields=("a",), message="m")
    out["one_field"] = "accepted"
except pydantic.ValidationError as exc:
    out["one_field"] = "a relationship relates at least two constants" in str(exc)
copied = inv.model_copy(update={"fields": ("a",)})
out["copy_unvalidated"] = list(copied.fields)
odd = inv.model_copy(update={"fields": 5})
out["copy_wrong_type"] = odd.fields
rc = LoopConstants().model_copy(update={"token_count_chars_per_token_json_struct": 0.5})
out["rc_copy"] = rc.token_count_chars_per_token_json_struct
print(json.dumps(out))
"""


@pytest.fixture(scope="module")
def pin_config() -> dict:
    tree = _pinned_tree()
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", PIN_CONFIG, str(tree)], capture_output=True, text=True,
                         env=env, check=True)
    return json.loads(out.stdout)


def test_field_reads_come_from_the_instance_dictionary() -> None:
    r = _record()
    # vars() reads every field, as the pin's __dict__ holds them all.
    assert list(vars(r)) == list(PROBE.model_fields)
    assert r.name == "Read"
    assert list(vars(r)) == list(PROBE.model_fields)
    assert vars(r)["duration_ms"] == 0
    copied = r.model_copy(update={"duration_ms": 3})
    assert vars(copied)["duration_ms"] == 3  # a copy is built with its fields written
    with pytest.raises(AttributeError):
        r.no_such_field


def test_a_host_field_keeps_the_object_and_stays_out_of_dumps(pin_config) -> None:
    def pred(values):
        return True

    inv = _rs._GroupInvariantProbe(key="k", fields=("a", "b"), message="m", predicate=pred)
    assert (inv.predicate is pred) is pin_config["predicate_kept"]
    dumped = inv.model_dump()
    assert json.loads(json.dumps(dumped)) == pin_config["dump"]
    assert {k: type(v).__name__ for k, v in dumped.items()} == pin_config["dump_types"]
    assert json.loads(inv.model_dump_json()) == json.loads(pin_config["dump_json"])
    assert list(vars(inv)) == pin_config["dict_keys"]
    assert _rs._GroupInvariantProbe(key="k", fields=("a", "b"), message="m").predicate is pin_config["default_predicate"]


def test_a_subclass_is_a_subclass(pin_config) -> None:
    parent, child = _rs._InvariantProbe, _rs._GroupInvariantProbe
    assert issubclass(child, parent) is pin_config["subclass"]
    inv = child(key="k", fields=("a", "b"), message="m")
    assert isinstance(inv, parent)
    with pytest.raises(pydantic.ValidationError, match="a relationship relates at least two constants"):
        child(key="k", fields=("a",), message="m")
    assert pin_config["one_field"] is True


def test_model_copy_does_not_validate(pin_config) -> None:
    inv = _rs._GroupInvariantProbe(key="k", fields=("a", "b"), message="m")
    assert list(inv.model_copy(update={"fields": ("a",)}).fields) == pin_config["copy_unvalidated"]
    assert inv.model_copy(update={"fields": 5}).fields == pin_config["copy_wrong_type"]
    full = json.loads(subprocess.run(
        [sys.executable, "-P", "-c",
         "import json, sys; sys.path.insert(0, sys.argv[1]); "
         "from protocore.contracts.runtime_constants import LoopConstants; "
         "print(json.dumps(LoopConstants().model_dump(mode='json')))", str(_pinned_tree())],
        capture_output=True, text=True, check=True, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}).stdout)
    rc = _rs._LoopConstantsProbe(**full)
    copied = rc.model_copy(update={"token_count_chars_per_token_json_struct": 0.5})
    assert copied.token_count_chars_per_token_json_struct == pin_config["rc_copy"]
