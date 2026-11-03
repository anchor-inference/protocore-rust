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
