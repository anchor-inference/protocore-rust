# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a native dataclass says of its fields on the class, against the pin.

On the pin, a ``slots=True`` class holds a member descriptor per field and a
class without slots holds each field's plain default as a class attribute (a
field with a factory or without a default has none). A native instance holds no
slot and no dictionary, so each field is a data descriptor instead that reads
the instance and answers the class the way the pin's attribute does: itself for
a slotted class, the default or an ``AttributeError`` for the other. Every
frozen native dataclass of the catalog is asked ``hasattr``, ``getattr`` and
the value read back from an instance.
"""
from __future__ import annotations

import dataclasses
import importlib
import json
import os
import re
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import dataclasses, importlib, json, re, sys
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])
    catalog = open(sys.argv[2]).read()
    segment = catalog[catalog.index("DATACLASSES"):]
    out = {}
    for module, name in re.findall(r'DataclassSpec \\{\\s+module: "([\\w.]+)",\\s+name: "(\\w+)"', segment):
        try:
            cls = getattr(importlib.import_module(module), name)
            fields = dataclasses.fields(cls)
        except Exception:
            continue
        slots = bool(cls.__dataclass_params__.slots)
        for field in fields:
            row = {"slots": slots}
            row["native"] = hasattr(cls, "__protocore_field__")
            row["has"] = hasattr(cls, field.name)
            try:
                value = getattr(cls, field.name)
                row["kind"] = (
                    "self-descriptor" if slots and hasattr(value, "__get__") and hasattr(value, "__set__")
                    else repr(value)[:60]
                )
            except AttributeError as error:
                row["kind"] = "AttributeError"
            try:
                row["no_class_write"] = None
                setattr(cls, "__probe__", 1)
                delattr(cls, "__probe__")
            except BaseException as error:
                row["no_class_write"] = type(error).__name__
            out[f"{module}.{name}.{field.name}"] = row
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


def test_the_probe_asks_both_kinds_of_class(answers) -> None:
    pin, wheel = answers
    assert {row["slots"] for row in pin.values()} == {True, False}
    assert {row["slots"] for row in wheel.values() if row["native"]} == {True, False}


def test_the_class_says_of_each_field_what_the_pin_says(answers) -> None:
    pin, wheel = answers
    # Only the classes the dataclass macro makes: a class written by hand
    # (a mutable one holds pyo3 get/set attributes) answers for itself.
    macro = {k: {n: v for n, v in row.items() if n != "native"} for k, row in wheel.items() if row["native"]}
    assert len(macro) >= 50
    pinned = {k: {n: v for n, v in row.items() if n != "native"} for k, row in pin.items()}
    wrong = {k: {"pin": pinned.get(k), "wheel": row} for k, row in macro.items() if row != pinned.get(k)}
    assert not wrong, f"{len(wrong)} differ\n" + json.dumps(dict(list(wrong.items())[:8]), indent=1)[:3000]


def test_the_cases_from_the_report() -> None:
    from protocore.contracts.events import ByReferenceField
    from protocore.contracts.middleware import LifecycleRegistration
    from protocore.contracts.reasoning_effort import EffortRequest

    assert hasattr(EffortRequest, "model") and hasattr(LifecycleRegistration, "kind")
    assert ByReferenceField.digest_field is None and ByReferenceField.complete_field is None
    assert not hasattr(ByReferenceField, "field")
    assert "EffortRequest" in repr(EffortRequest.model) and "model" in repr(EffortRequest.model)


def test_an_instance_still_reads_its_own_values() -> None:
    from protocore.contracts.events import ByReferenceField

    made = ByReferenceField("payload", "d", "c")
    assert (made.field, made.digest_field, made.complete_field) == ("payload", "d", "c")
    assert [f.name for f in dataclasses.fields(made)] == ["field", "digest_field", "complete_field"]
    assert importlib.import_module("protocore.contracts.events").ByReferenceField("x").digest_field is None
    assert re.fullmatch(r"ByReferenceField\(.*\)", repr(made))
