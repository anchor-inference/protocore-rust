# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The facade's callables read as the pin's to ``inspect``.

The tables of ``crates/protocore-py/src/surface/facade_signatures/`` are the
pin's ``inspect.signature`` of every callable the extension cannot state
itself (``export/scripts/gen_pin_signatures.py``). Each of them, imported
from the facade, has exactly the signature the pin's object has on the
interpreter the test runs on (the table is written on one interpreter, and
another renders the same annotations otherwise: ``Optional[X]`` reads
``X | None`` on 3.14), and what the pin declares
``async`` is a coroutine function (or an async generator function) again:
``mock.create_autospec`` makes an ``AsyncMock`` of it.
"""
from __future__ import annotations

import asyncio
import importlib
import inspect
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from unittest import mock

import pytest

import protocore._rs

TABLES = Path(__file__).resolve().parents[1] / "src" / "surface" / "facade_signatures"
INDEX = json.loads((TABLES / "index.json").read_text(encoding="utf-8"))
ROWS = json.loads((TABLES / "rows.json").read_text(encoding="utf-8"))
#: An object's address in a repr, which the table does not keep.
ADDRESS = re.compile(r" at 0x[0-9a-fA-F]+")

#: Run on the pinned checkout: ``inspect.signature`` of each key, as text.
_PIN_SIGNATURES = r"""
import importlib, inspect, json, re, sys, warnings
warnings.simplefilter("ignore")
sys.path.insert(0, sys.argv[1])
address = re.compile(r" at 0x[0-9a-fA-F]+")
out = {}
for key in json.load(sys.stdin):
    module, _, path = key.partition(":")
    obj = importlib.import_module(module)
    for part in path.split("."):
        obj = getattr(obj, part)
    out[key] = address.sub("", str(inspect.signature(obj)))
json.dump(out, sys.stdout)
"""


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


@pytest.fixture(scope="module")
def pin_signatures() -> dict[str, str]:
    """The pin's signature of every row, read on this very interpreter."""
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    env.pop("PYTHONPATH", None)
    out = subprocess.run([sys.executable, "-P", "-c", _PIN_SIGNATURES, str(tree)], input=json.dumps(sorted(ROWS)),
                         capture_output=True, text=True, env=env, cwd="/", timeout=300)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


def _resolve(key: str):
    module, _, path = key.partition(":")
    obj = importlib.import_module(module)
    for part in path.split("."):
        obj = getattr(obj, part)
    return obj


def test_every_row_was_applied() -> None:
    assert protocore._rs._pin_signatures_missing == []
    assert sorted([*INDEX["callables"], *INDEX["class_keys"]]) == sorted(ROWS)


@pytest.mark.parametrize("key", sorted(ROWS))
def test_the_facade_object_reads_as_the_pin(key: str, pin_signatures: dict[str, str]) -> None:
    row = ROWS[key]
    obj = _resolve(key)
    assert ADDRESS.sub("", str(inspect.signature(obj))) == pin_signatures[key]
    assert inspect.iscoroutinefunction(obj) is (row["async"] == "co")
    assert inspect.isasyncgenfunction(obj) is (row["async"] == "ag")


@pytest.mark.parametrize(
    ("module", "cls", "method"),
    [
        ("protocore.runtime.query_engine", "QueryEngine", "resume_from_snapshot"),
        ("protocore.runtime.query_engine", "QueryEngine", "answer_pending"),
        ("protocore.hooks.manager", "HookManager", "dispatch"),
        ("protocore.events", "EventBus", "publish"),
    ],
)
def test_autospec_makes_an_async_mock(module: str, cls: str, method: str) -> None:
    spec = mock.create_autospec(getattr(importlib.import_module(module), cls), instance=True)
    assert isinstance(getattr(spec, method), mock.AsyncMock)


def test_a_wrapped_coroutine_still_runs_natively() -> None:
    from protocore.runtime.runtime_constants import StaticRuntimeConstantsProvider

    provider = StaticRuntimeConstantsProvider()
    assert inspect.iscoroutinefunction(provider.get)
    constants = asyncio.run(provider.get("tenant"))
    assert constants.model_context_window > 0


def test_a_host_subclass_does_not_take_the_bases_signature() -> None:
    from protocore.runtime.usage import TokenUsage

    class Mine(TokenUsage):
        def __init__(self, extra: int, **kwargs: int) -> None:
            super().__init__(**kwargs)
            self.extra = extra

    assert str(inspect.signature(Mine)) == "(extra: 'int', **kwargs: 'int') -> 'None'"
