# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``resume_from_snapshot`` takes ``Message`` objects in ``history``, as the pin does.

The pin restores ``[Message.model_validate(m) for m in history]``: a
``Message`` is taken as it is (the object stays the history's own), a mapping
is validated (a ``datetime`` or bytes inside it are fine), and anything else
is the model's ``ValidationError``. ``test_resume_message_history_probe.py``
asks the same questions of the pinned checkout, on the reference interpreter,
and of the wheel.
"""
from __future__ import annotations

import asyncio
import json
from pathlib import Path

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_resume_message_history_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_the_objects_kept(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["one message: identity"]["value"] is True
    assert pin["rich: identity"]["value"] == [True, True]
    assert pin["mixed: identity"]["value"] == [False, True]
    assert pin["set later: edited in place"]["value"][1]["later"] == "int:2"
    assert pin["a stranger: str"]["raised"] == "ValidationError"
    assert pin["failed resume leaves the engine"]["value"] == ["ValidationError", "int:0"]


def _engine():  # type: ignore[no-untyped-def]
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

    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65536)),
        llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())


def _resume(history: object) -> object:
    target = _engine()
    snapshot = dict(target.snapshot())
    snapshot["history"] = history
    asyncio.run(target.resume_from_snapshot(snapshot))
    return target


def test_a_message_is_the_object_the_history_holds() -> None:
    from protocore.contracts.types import Message, TextBlock

    first = Message(role="user", content_blocks=[TextBlock(text="a")])
    second = Message(role="assistant", content_blocks=[TextBlock(text="b")])
    target = _resume([first, second.model_dump(), first])
    assert [len(target.history), target.history[0] is first, target.history[2] is first] == [3, True, True]
    assert target.history[1] is not second and target.history[1] == second
    first.metadata["after"] = 1
    assert target.snapshot()["history"][0]["metadata"] == {"after": 1}
