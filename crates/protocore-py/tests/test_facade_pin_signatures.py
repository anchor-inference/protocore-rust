# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The facade's callables read as the pin's to ``inspect``.

The tables of ``crates/protocore-py/src/surface/facade_signatures/`` are the
pin's ``inspect.signature`` of every callable the extension cannot state
itself (``export/scripts/gen_pin_signatures.py``). Each of them, imported
from the facade, has exactly the pin's signature, and what the pin declares
``async`` is a coroutine function (or an async generator function) again:
``mock.create_autospec`` makes an ``AsyncMock`` of it.
"""
from __future__ import annotations

import asyncio
import importlib
import inspect
import json
import re
from pathlib import Path
from unittest import mock

import pytest

import protocore._rs

TABLES = Path(__file__).resolve().parents[1] / "src" / "surface" / "facade_signatures"
CALLABLES = json.loads((TABLES / "callables.json").read_text(encoding="utf-8"))
CLASSES = json.loads((TABLES / "classes.json").read_text(encoding="utf-8"))
ROWS = {**CALLABLES["callables"], **CLASSES}
#: An object's address in a repr, which the table does not keep.
ADDRESS = re.compile(r" at 0x[0-9a-f]+")


def _resolve(key: str):
    module, _, path = key.partition(":")
    obj = importlib.import_module(module)
    for part in path.split("."):
        obj = getattr(obj, part)
    return obj


def test_every_row_was_applied() -> None:
    assert protocore._rs._pin_signatures_missing == []
    assert sorted(CALLABLES["class_keys"]) == sorted(CLASSES)


@pytest.mark.parametrize("key", sorted(ROWS))
def test_the_facade_object_reads_as_the_pin(key: str) -> None:
    row = ROWS[key]
    obj = _resolve(key)
    assert ADDRESS.sub("", str(inspect.signature(obj))) == row["sig"]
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
