# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""LoopConstants, the budgets, the native estimator and the constants registry against the pin.

The pin's answers are computed in a child interpreter with the pinned checkout
first on ``sys.path`` (its package is also called ``protocore``);
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it), otherwise the
one under ``export/pinned/``.
"""
from __future__ import annotations

import dataclasses
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
from pydantic import ValidationError
from pydantic.fields import FieldInfo

from protocore._rs._native import estimate_tokens as native_estimate
from protocore._rs.contracts.config import build_loop_group
from protocore._rs.contracts.runtime_constants import LoopConstants
from protocore._rs.runtime.context.budgets import TokenBudgets, derive_budgets


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


TEXTS = [
    "",
    "a",
    "Привет \\u0440 日本 {\"k\": [1]}",
    "lone \ud800 surrogate and \udfff",
    "\\u04" + "\ud83d",
    "x" * 4097,
]

PIN_SIDE = r"""
import json, sys
sys.path.insert(0, sys.argv[1])
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.config import ConstantsRegistry, build_loop_group
from protocore.runtime.context.budgets import derive_budgets
from protocore.runtime.token_counting import estimate_tokens_python
texts = json.loads(sys.argv[2])
rc = LoopConstants()
out = {}
out["estimates"] = [estimate_tokens_python(t, rc) for t in texts]
try:
    estimate_tokens_python("abc", rc.model_copy(update={"token_count_chars_per_token_cjk": 0.0}))
except Exception as exc:
    out["zero_ratio"] = [type(exc).__name__, str(exc)]
out["fields"] = {
    name: [repr(f.annotation), [repr(m) for m in f.metadata], f.json_schema_extra, repr(f.get_default()),
           f.description, f.is_required()]
    for name, f in LoopConstants.model_fields.items()
}
group = build_loop_group()
out["group"] = json.loads(group.model_dump_json())
out["invariants"] = [i.key for i in group.invariants]
registry = ConstantsRegistry()
registry.declare(group)
values = {**rc.model_dump(), "compaction_trigger_ratio": 0.99, "model_context_window": 0}
repaired, reset = registry.repair(values)
out["repair"] = [reset, repaired["compaction_trigger_ratio"], repaired["model_context_window"]]
out["validate"] = list(registry.validate(values))
budgets = derive_budgets(LoopConstants(model_context_window=32768))
out["budgets_repr"] = repr(budgets)
out["budgets_hash_equal"] = hash(budgets) == hash(derive_budgets(LoopConstants(model_context_window=32768)))
print(json.dumps(out, default=repr))
"""


@pytest.fixture(scope="module")
def pin() -> dict:
    tree = _pinned_tree()
    if not (tree / "protocore").is_dir():
        pytest.skip(f"no pinned checkout at {tree}")
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    out = subprocess.run([sys.executable, "-P", "-c", PIN_SIDE, str(tree), json.dumps(TEXTS)],
                         capture_output=True, text=True, env=env, check=True)
    return json.loads(out.stdout)


def _ratios(rc: LoopConstants) -> tuple[float, ...]:
    return (
        rc.token_count_chars_per_token_latin,
        rc.token_count_chars_per_token_cyrillic,
        rc.token_count_chars_per_token_cyrillic_json_escape,
        rc.token_count_chars_per_token_cjk,
        rc.token_count_chars_per_token_json_struct,
    )


def test_the_native_estimate_is_the_pin_s_lone_surrogates_included(pin: dict) -> None:
    rc = LoopConstants()
    assert [native_estimate(text, *_ratios(rc)) for text in TEXTS] == pin["estimates"]


def test_a_zero_ratio_raises_what_python_raises(pin: dict) -> None:
    with pytest.raises(ZeroDivisionError) as caught:
        native_estimate("abc", 4.0, 2.5, 1.2, 0.0, 3.5)
    assert [type(caught.value).__name__, str(caught.value)] == pin["zero_ratio"]
    assert native_estimate("", 0.0, 0.0, 0.0, 0.0, 0.0) == 0


def test_a_sum_past_i64_is_a_python_int() -> None:
    assert native_estimate("a" * 10, 1e-300, 1.0, 1.0, 1.0, 1.0) == int(round(10 / 1e-300))


def test_model_fields_are_pydantic_s_field_infos_with_the_pin_s_surface(pin: dict) -> None:
    fields = LoopConstants.model_fields
    assert list(fields) == list(pin["fields"])
    for name, info in fields.items():
        assert isinstance(info, FieldInfo)
        annotation, metadata, extra, default, description, required = pin["fields"][name]
        assert [repr(info.annotation), [repr(m) for m in info.metadata], info.json_schema_extra,
                repr(info.get_default()), info.description, info.is_required()] == [
            annotation, metadata, extra, default, description, required], name
    assert LoopConstants.model_fields["compaction_tracked_tool_names"] is fields["compaction_tracked_tool_names"]


def test_the_loop_group_is_the_pin_s(pin: dict) -> None:
    group = build_loop_group()
    assert json.loads(group.model_dump_json()) == pin["group"]
    assert [i.key for i in group.invariants] == pin["invariants"]


def test_the_registry_repairs_and_validates_as_the_pin_does(pin: dict) -> None:
    from protocore._rs.contracts.config import ConstantsRegistry

    registry = ConstantsRegistry()
    registry.declare(build_loop_group())
    values = {**LoopConstants().model_dump(), "compaction_trigger_ratio": 0.99, "model_context_window": 0}
    repaired, reset = registry.repair(values)
    assert [list(reset), repaired["compaction_trigger_ratio"], repaired["model_context_window"]] == pin["repair"]
    assert list(registry.validate(values)) == pin["validate"]


def test_a_snapshot_that_breaks_a_field_bound_is_refused() -> None:
    with pytest.raises(ValidationError, match="longfile_plateau_min_mutations"):
        LoopConstants(longfile_plateau_min_mutations=0)


def test_token_budgets_answer_as_the_pin_s_frozen_dataclass(pin: dict) -> None:
    budgets = derive_budgets(LoopConstants(model_context_window=32768))
    assert repr(budgets) == pin["budgets_repr"]
    again = derive_budgets(LoopConstants(model_context_window=32768))
    assert budgets == again and (hash(budgets) == hash(again)) is pin["budgets_hash_equal"]
    with pytest.raises(dataclasses.FrozenInstanceError):
        budgets.max_context = 0  # type: ignore[misc]
    rebuilt = TokenBudgets(*[getattr(budgets, name) for name in TokenBudgets.__match_args__])
    assert rebuilt == budgets


def test_a_copy_shares_the_snapshot_and_an_update_reaches_the_native_value() -> None:
    rc = LoopConstants()
    tuned = rc.model_copy(update={"model_context_window": 32768})
    assert derive_budgets(tuned).max_context == 32768
    assert derive_budgets(rc).max_context == rc.model_context_window


# --------------------------------------------------------------------------
# Subclasses, validation errors and values the snapshot cannot hold, side by
# side with the pin (the same program in a child interpreter on each)
# --------------------------------------------------------------------------

BEHAVIOUR = r"""
import copy, json, pickle, sys
if sys.argv[1]:
    sys.path.insert(0, sys.argv[1])
from pydantic import (BaseModel, Field, PrivateAttr, ValidationError, computed_field, field_serializer,
                      field_validator, model_validator)
from protocore.contracts.runtime_constants import LoopConstants as L

out = {}
def t(label, f):
    try:
        out[label] = ["ok", repr(f())]
    except ValidationError as e:
        out[label] = ["ValidationError", e.title, json.loads(json.dumps(e.errors(include_url=False), default=repr))]
    except Exception as e:
        out[label] = [type(e).__name__, str(e)]

class H(L):
    request_context_safety_tokens: int = Field(default=2048, ge=0)
    host_only: int = Field(default=7, ge=0)

class V(H):
    a: int = 1
    b: int = 2

    @model_validator(mode="after")
    def _ab(self):
        if self.a > self.b:
            raise ValueError("a must be <= b")
        return self

class M(BaseModel):
    rc: L

class P(H):
    _cache: dict = PrivateAttr(default_factory=dict)
    _tag: str = PrivateAttr(default="t")

    @computed_field
    @property
    def doubled(self) -> int:
        return self.host_only * 2

    @field_validator("host_only")
    @classmethod
    def _check(cls, v):
        return v

    @field_serializer("host_only")
    def _shown(self, v):
        return v * 10

    def model_post_init(self, context):
        self._cache["seen"] = True

def mutated(x):
    x._cache["z"] = 1
    return x

def assigned(x):
    x._tag = "u"
    return x

t("sub default", lambda: H().host_only)
t("sub keyword", lambda: H(host_only=9).host_only)
t("sub override", lambda: H().request_context_safety_tokens)
t("sub validate type", lambda: type(H.model_validate({})).__name__)
t("sub validate json", lambda: H.model_validate_json('{"host_only": "4"}').host_only)
t("sub own error", lambda: H(host_only=-1))
t("sub two errors", lambda: H(host_only="x", model_context_window=0))
t("sub extra", lambda: H(nope=1))
t("sub dump tail", lambda: list(H(host_only=3).model_dump().items())[-1])
t("sub dump json tail", lambda: H(host_only=3).model_dump_json()[-16:])
t("sub fields set", lambda: sorted(H(host_only=3).model_fields_set))
t("sub exclude unset", lambda: H(host_only=3).model_dump(exclude_unset=True))
t("sub copy", lambda: (type(H().model_copy(update={"host_only": 11})).__name__, H().model_copy(update={"host_only": 11}).host_only))
t("sub deepcopy", lambda: copy.deepcopy(H(host_only=4)).host_only)
t("sub eq", lambda: (H() == H(), H() == H(host_only=8), H() == L()))
t("sub fields", lambda: (len(H.model_fields), H.model_fields["host_only"].default))
t("sub repr", lambda: repr(H())[:40])
t("sub schema", lambda: (H.model_json_schema()["title"], "host_only" in H.model_json_schema()["properties"]))
t("sub setattr", lambda: setattr(H(), "host_only", 1))
t("sub is base", lambda: isinstance(H(), L))
t("validator ok", lambda: V(a=1, b=3).b)
t("validator refuses", lambda: V(a=5))
t("sub pickle", lambda: (type(pickle.loads(pickle.dumps(H(host_only=9)))).__name__,
                         pickle.loads(pickle.dumps(H(host_only=9))).host_only))
t("sub pickle eq", lambda: pickle.loads(pickle.dumps(H(host_only=9))) == H(host_only=9))
t("sub pickle default", lambda: pickle.loads(pickle.dumps(H())) == H())
t("sub pickle fields set", lambda: sorted(pickle.loads(pickle.dumps(H(host_only=9))).model_fields_set))
t("sub pickle protocol 0", lambda: pickle.loads(pickle.dumps(H(host_only=2), protocol=0)).host_only)
t("sub pickle subclass of sub", lambda: pickle.loads(pickle.dumps(V(a=1, b=2))) == V(a=1, b=2))
t("computed field", lambda: P(host_only=3).doubled)
t("computed field in dump", lambda: P(host_only=3).model_dump()["doubled"])
t("computed field in json", lambda: json.loads(P(host_only=3).model_dump_json())["doubled"])
t("computed after copy", lambda: P(host_only=3).model_copy(update={"host_only": 5}).doubled)
t("computed fields", lambda: sorted(P.model_computed_fields))
t("serializer", lambda: P(host_only=3).model_dump()["host_only"])
t("validator function", lambda: P._check(4))
t("private default", lambda: (P()._cache, P()._tag))
t("private assigned", lambda: assigned(P())._tag)
t("private kept by copy", lambda: mutated(P()).model_copy()._cache)
t("private kept by deepcopy", lambda: copy.deepcopy(mutated(P()))._cache)
t("private kept by pickle", lambda: pickle.loads(pickle.dumps(mutated(P())))._cache)
t("private not dumped", lambda: "_cache" in P().model_dump())
t("private in eq", lambda: (mutated(P()) == P(), P() == P()))
t("private view", lambda: P().__pydantic_private__)
t("private on a sub without any", lambda: H().__pydantic_private__)
t("pickled computed", lambda: pickle.loads(pickle.dumps(P(host_only=3))).doubled)
t("delete a field", lambda: delattr(H(), "host_only"))
t("in a model", lambda: type(M(rc={}).rc).__name__)
t("in a model dump", lambda: M(rc=L()).model_dump()["rc"]["model_context_window"])
t("extra", lambda: L(foo=1))
t("int parsing", lambda: L(model_context_window="abc"))
t("nan bounded", lambda: L(compaction_trigger_ratio=float("nan")))
t("inf int", lambda: L(model_context_window=float("inf")))
t("fraction", lambda: L(model_context_window=4096.5))
t("relationship", lambda: L(compaction_trigger_ratio=0.99, compaction_emergency_ratio=0.5))
t("json number", lambda: L.model_validate_json('{"model_context_window": 1e400}'))
t("json extra", lambda: L.model_validate_json('{"foo": 1}'))
t("frozen", lambda: setattr(L(), "model_context_window", 5))
t("positional", lambda: L(1))
t("big int", lambda: L(model_context_window=10**30).model_context_window)
t("big int dump", lambda: L(model_context_window=10**30).model_dump()["model_context_window"])
t("big int json", lambda: L(model_context_window=10**30).model_dump_json()[:45])
t("big int json in", lambda: L.model_validate_json('{"model_context_window": 100000000000000000000000000000}').model_context_window)
t("nan unbounded", lambda: repr(L.model_validate({"llm_output_max_tokens_ratio": float("nan")}).llm_output_max_tokens_ratio))
t("fields set", lambda: sorted(L(model_context_window=4096, loop_guard_enabled=True).model_fields_set))
t("fields set validate", lambda: sorted(L.model_validate({"model_context_window": 4096}).model_fields_set))
print(json.dumps(out))
"""


def _behaviour(pinned: str) -> dict:
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    out = subprocess.run([sys.executable, "-P", "-c", BEHAVIOUR, pinned],
                         capture_output=True, text=True, env=env, check=True)
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def behaviours() -> tuple[dict, dict]:
    tree = _pinned_tree()
    if not (tree / "protocore").is_dir():
        pytest.skip(f"no pinned checkout at {tree}")
    return _behaviour(str(tree)), _behaviour("")


@pytest.mark.parametrize("label", [line.split('"')[1] for line in BEHAVIOUR.splitlines() if line.startswith('t("')])
def test_loop_constants_and_its_subclasses_answer_as_the_pin(label: str, behaviours: tuple[dict, dict]) -> None:
    pin, wheel = behaviours
    assert wheel[label] == pin[label]


def test_a_value_the_snapshot_cannot_hold_refuses_the_native_reader() -> None:
    # Pydantic takes an integer past 64 bits; the instance reads it back as
    # given, and a native reader that would compute with another number
    # refuses rather than use the nearest bound.
    rc = LoopConstants(model_context_window=10**30)
    assert rc.model_context_window == 10**30
    with pytest.raises(OverflowError, match="model_context_window"):
        derive_budgets(rc)


class NotABaseModel(AssertionError):
    """The class is the extension's, not a subclass of pydantic.BaseModel."""


@pytest.mark.xfail(
    reason="LoopConstants is the extension's class; it answers Pydantic's protocol (validation, dumps, "
           "copies, subclasses, fields of other models) but is not a pydantic.BaseModel subclass - the model "
           "base of the types area is what can make it one",
    raises=NotABaseModel, strict=True,
)
def test_loop_constants_is_a_pydantic_model() -> None:
    from pydantic import BaseModel

    if not isinstance(LoopConstants(), BaseModel):
        raise NotABaseModel()
