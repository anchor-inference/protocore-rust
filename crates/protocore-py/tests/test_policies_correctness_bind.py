# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``persist_correctness``, ``commit_usage`` and ``mark_intent_recovery`` of
``correctness_bind``, and ``execution_profile._logger``, as the pin's.

The three functions take any engine and read it through its attributes
(``correctness_bind.py:16-52``, ``109-125``); a function they call is looked
up by its module name when they run, so a host's replacement is called. The
same tests pass on the pin.
"""
from __future__ import annotations

import logging
from types import SimpleNamespace

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime import correctness_bind, execution_profile, telemetry, usage_ledger
from protocore.runtime.events import EventType, TurnEvent


def _engine(**rc: object) -> SimpleNamespace:
    persisted: list[object] = []
    engine = SimpleNamespace(
        config=SimpleNamespace(run_id="run-1", rc=LoopConstants(**rc)),
        usage_rows=[],
        spans=[],
        persisted=persisted,
    )
    engine.persist_correctness = persisted.append
    return engine


def test_persist_correctness_calls_the_engine_s_writer() -> None:
    engine = _engine()
    assert correctness_bind.persist_correctness(engine) is None
    assert engine.persisted == [engine]
    # Nothing callable there: nothing happens.
    assert correctness_bind.persist_correctness(SimpleNamespace(persist_correctness=3)) is None
    assert correctness_bind.persist_correctness(object()) is None


def test_commit_usage_appends_a_row_and_returns_its_event() -> None:
    engine = _engine(usage_ledger_enabled=True)
    first = correctness_bind.commit_usage(engine, kind="llm", input_tokens=3, output_tokens=4, success=True)
    event = correctness_bind.commit_usage(engine, kind="tool", success=False, operation_id="op")
    assert isinstance(event, TurnEvent) and isinstance(first, TurnEvent)
    assert event.type is EventType.USAGE_COMMITTED
    assert event.run_id == "run-1"
    assert [row.seq for row in engine.usage_rows] == [1, 2]
    assert event.payload == engine.usage_rows[-1].to_dict()
    assert (engine.usage_rows[1].input_tokens, engine.usage_rows[1].operation_id) == (0, "op")
    assert engine.persisted == [engine, engine]


def test_commit_usage_is_nothing_when_the_ledger_is_off() -> None:
    engine = _engine(usage_ledger_enabled=False)
    assert correctness_bind.commit_usage(engine, kind="llm", success=True) is None
    assert engine.usage_rows == [] and engine.persisted == []


def test_commit_usage_calls_the_names_a_host_replaced(monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[str] = []
    monkeypatch.setattr(usage_ledger, "append_usage", lambda rows, **kw: calls.append(kw["kind"]) or [])
    monkeypatch.setattr(correctness_bind, "persist_correctness", lambda engine: calls.append("persist"))
    engine = _engine(usage_ledger_enabled=True)
    assert correctness_bind.commit_usage(engine, kind="llm", success=True) is None
    assert calls == ["llm", "persist"]


def test_commit_usage_binds_the_pin_s_signature() -> None:
    with pytest.raises(TypeError):
        correctness_bind.commit_usage(_engine(), kind="llm")
    with pytest.raises(TypeError):
        correctness_bind.commit_usage(_engine(), "llm", success=True)


def test_mark_intent_recovery_marks_a_span() -> None:
    engine = _engine(telemetry_spans_enabled=True)
    intent = SimpleNamespace(tool_name="read", operation_id=42)
    (event,) = correctness_bind.mark_intent_recovery(engine, intent)
    assert event.type is EventType.RECOVERY_MARKED
    (span,) = engine.spans
    assert span.attributes == {"tool": "read", "recovery": True, "intent_id": "42"}
    assert event.payload == span.to_dict()
    # An intent without the attributes: the defaults.
    (event,) = correctness_bind.mark_intent_recovery(engine, object())
    assert engine.spans[-1].attributes == {"tool": "", "recovery": True, "intent_id": ""}


def test_mark_intent_recovery_is_nothing_without_spans() -> None:
    engine = _engine(telemetry_spans_enabled=False)
    events = correctness_bind.mark_intent_recovery(engine, SimpleNamespace(tool_name="t", operation_id="o"))
    assert events == [] and engine.spans == []


def test_mark_intent_recovery_calls_the_names_a_host_replaced(monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[object] = []
    monkeypatch.setattr(telemetry, "start_span", lambda name, **kw: seen.append((name, kw["tool"])) or None)
    assert correctness_bind.mark_intent_recovery(_engine(), SimpleNamespace(tool_name="t")) == []
    assert seen == [("tool", "t")]


def test_execution_profile_logger_is_the_module_s() -> None:
    logger = execution_profile._logger
    assert isinstance(logger, logging.Logger)
    assert logger.name == "protocore.runtime.execution_profile"
    assert logger is logging.getLogger("protocore.runtime.execution_profile")
