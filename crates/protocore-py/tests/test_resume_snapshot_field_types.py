# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A snapshot field of the wrong type is refused as the reference refuses it.

The reference reads every list field of a snapshot as ``value or []`` and
iterates it: ``None``, an empty value and anything iterable (a dict's keys, a
string's characters) pass; a number or ``True`` is the ``TypeError`` of
iterating it, raised before the engine changed. Reading such a field as
"empty" instead would resume a run without its open intents or its tool-call
ledger. The other fields fail with the reference's exception class too:
``int()`` of ``None`` is a ``TypeError``, ``.get`` on a non-mapping an
``AttributeError``, a malformed interrupt list ``InterruptResolutionError``.
"""
from __future__ import annotations

import asyncio
import copy
from typing import Any

import pydantic
import pytest

from protocore.contracts.interrupt import InterruptResolutionError
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=65536),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _resume(key: str, value: Any) -> tuple[BaseException | None, bool]:
    base = _engine().snapshot()
    snapshot = copy.deepcopy(base)
    snapshot[key] = value
    engine = _engine()
    before = engine.snapshot()
    try:
        asyncio.run(engine.resume_from_snapshot(snapshot))
    except Exception as exc:  # noqa: BLE001 - the class is the assertion
        return exc, engine.snapshot() != before
    return None, engine.snapshot() != before


LIST_FIELDS = ("tool_call_ledger", "discovered_tools", "tool_group_rules_given", "open_intents")


@pytest.mark.parametrize("key", LIST_FIELDS)
@pytest.mark.parametrize(("value", "name"), [(-1, "int"), (1.5, "float"), (True, "bool")])
def test_a_list_field_that_does_not_iterate_is_a_type_error(key: str, value: Any, name: str) -> None:
    error, mutated = _resume(key, value)
    assert type(error) is TypeError, (key, value, error)
    assert str(error) == f"'{name}' object is not iterable"
    assert not mutated


@pytest.mark.parametrize("key", LIST_FIELDS)
@pytest.mark.parametrize("value", [None, [], {}, "garbage"])
def test_a_list_field_that_iterates_or_is_empty_is_taken(key: str, value: Any) -> None:
    error, _ = _resume(key, value)
    assert error is None, (key, value, error)


@pytest.mark.parametrize(
    ("key", "value", "cls", "message"),
    [
        ("turn_count", None, TypeError,
         "int() argument must be a string, a bytes-like object or a real number, not 'NoneType'"),
        ("turn_count", [], TypeError,
         "int() argument must be a string, a bytes-like object or a real number, not 'list'"),
        ("turn_count", "garbage", ValueError, "invalid literal for int() with base 10: 'garbage'"),
        ("history", None, TypeError, "'NoneType' object is not iterable"),
        ("history", 1.5, TypeError, "'float' object is not iterable"),
        ("usage", "garbage", AttributeError, "'str' object has no attribute 'get'"),
        ("pending_interrupts", {}, InterruptResolutionError, "pending interrupts must be a list, got dict"),
        ("compaction", -1, AttributeError, "'int' object has no attribute 'get'"),
    ],
)
def test_a_field_of_the_wrong_type_fails_with_the_reference_class(
    key: str, value: Any, cls: type[BaseException], message: str
) -> None:
    error, mutated = _resume(key, value)
    assert type(error) is cls, (key, value, error)
    assert str(error) == message
    assert not mutated


@pytest.mark.parametrize(("key", "value", "model"), [("history", "garbage", "Message"), ("run_cause", {}, "RunCause")])
def test_a_value_a_model_refuses_is_the_models_validation_error(key: str, value: Any, model: str) -> None:
    # ``Message.model_validate(m)`` / ``RunCause.model_validate(raw)``: the
    # pydantic error, which is also a ``ValueError``.
    error, mutated = _resume(key, value)
    assert isinstance(error, pydantic.ValidationError), (key, value, error)
    assert isinstance(error, ValueError)
    assert error.title == model
    assert not mutated
