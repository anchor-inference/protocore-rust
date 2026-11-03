# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``inf``, ``-inf`` and ``nan`` given to a float field, against the pin.

No field of the pin sets ``allow_inf_nan``, so Pydantic's ``float`` takes all
three unless a constraint judges them (``nan`` fails every bound, ``inf`` meets
``Ge`` and fails ``Le``). For every float field of every model the catalog
declares (``float`` or ``float | None``), the pin and the wheel are given each
of the three through ``model_validate`` and the constructor, and answer alike:
the value held, or the error's type and location. A field the model validators
of ``LoopConstants`` relate to others answers with their error too.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import importlib, json, re, sys
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])
    import pydantic_core
    catalog = open(sys.argv[2]).read()
    out = {}
    for name, mod in re.findall(r'ModelSpec \\{\\n\\s+name: "(\\w+)",\\n\\s+module: "([\\w.]+)"', catalog):
        try:
            cls = getattr(importlib.import_module(mod), name)
            fields = cls.model_fields
        except Exception:
            continue
        for field, info in fields.items():
            if str(info.annotation) not in ("<class 'float'>", "float | None"):
                continue
            data = {}
            for other, other_info in fields.items():
                if other_info.is_required():
                    text = str(other_info.annotation)
                    data[other] = "x" if "str" in text else 1 if "int" in text else 1.0 if "float" in text else None
            base = dict(data)
            if info.is_required():
                base[field] = 1.0
            try:
                cls.model_validate(base)
            except Exception:
                continue
            for label, value in (("inf", float("inf")), ("ninf", float("-inf")), ("nan", float("nan"))):
                for how in ("validate", "ctor"):
                    payload = {**data, field: value}
                    try:
                        made = cls.model_validate(payload) if how == "validate" else cls(**payload)
                        got = getattr(made, field)
                        row = ["ok", "nan" if got != got else repr(got)]
                        row.append(repr(getattr(made.model_copy(), field)) if got == got else "nan")
                    except pydantic_core.ValidationError as error:
                        row = ["VE", [[x["type"], list(x["loc"])] for x in error.errors()]]
                    except Exception as error:
                        row = [type(error).__name__, str(error)[:80]]
                    out[f"{name}.{field}.{label}.{how}"] = row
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
    pin, _ = answers
    assert len(pin) >= 300
    assert any(row[0] == "ok" and row[1] == "inf" for row in pin.values())
    assert any(row[0] == "VE" and row[1][0][0] == "less_than_equal" for row in pin.values())


def test_every_float_field_takes_and_refuses_them_as_the_pin_does(answers) -> None:
    pin, wheel = answers
    # A model not built in this wheel has no entries on its side.
    assert len(wheel) >= 250
    wrong = {k: {"pin": pin[k], "wheel": wheel[k]} for k in wheel if wheel[k] != pin.get(k)}
    assert not wrong, f"{len(wrong)} differ\n" + json.dumps(dict(list(wrong.items())[:8]), indent=1)[:4000]


def test_an_infinite_value_is_held_as_given() -> None:
    from protocore.contracts.llm import LLMResponseUsage

    usage = LLMResponseUsage(response_cost_usd=float("inf"))
    assert usage.response_cost_usd == math.inf
    assert LLMResponseUsage.model_validate({"response_cost_usd": float("nan")}).response_cost_usd != 0.0


def test_a_constraint_judges_them_as_numbers() -> None:
    from pydantic import ValidationError

    from protocore.contracts.resilience import RetryBudgetState

    ok = RetryBudgetState(tokens=1.0, max_tokens=float("inf"), token_ratio=float("inf"), suppress_below_ratio=0.5)
    assert ok.max_tokens == math.inf
    with pytest.raises(ValidationError) as caught:
        RetryBudgetState(tokens=1.0, max_tokens=1.0, token_ratio=0.0, suppress_below_ratio=float("nan"))
    assert caught.value.errors()[0]["type"] == "less_than_equal"
