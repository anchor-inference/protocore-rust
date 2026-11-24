# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An integer past 64 bits in a ``dict[str, Any]`` field is kept, dumped, written as JSON and resumed as the pin does.

``test_types_big_integers_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel: ``Message.metadata``
read, dumped (python and JSON mode, with ``exclude_unset``, ``include``),
written as JSON text (compact, indented, ``ensure_ascii``), copied, pickled,
validated from a dictionary and from JSON text, and carried through
``snapshot()`` and ``resume_from_snapshot()``.
"""
from __future__ import annotations

import asyncio
import copy
import json
from pathlib import Path

import pytest

from pin_compare import differ, fixture_of

PROBE = Path(__file__).with_name("test_types_big_integers_probe.py")
answers = fixture_of(PROBE)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    gone = differ(pin, wheel)
    assert not gone, json.dumps(gone, indent=1)[:9000]


def test_the_probe_sees_the_integers_kept(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["dump"]["value"]["n"] == "int:1180591620717411303424"
    assert pin["snapshot keeps a set history"]["value"][0]["list"][1] == "int:-1180591620717411303424"
    assert '"n":1180591620717411303424' in pin["dump_json"]["value"]
    assert pin["validate_json negative"]["value"] == {"n": "int:-1180591620717411303424"}
    assert pin["validate_json float stays"]["value"]["n"].startswith("float:")


def test_a_dump_and_a_snapshot_hold_the_integer_not_none() -> None:
    from protocore.contracts.types import Message

    made = Message(role="user", metadata={"n": 2**70})
    assert made.model_dump()["metadata"] == {"n": 2**70}
    assert json.loads(made.model_dump_json())["metadata"] == {"n": 2**70}
    assert Message.model_validate_json('{"role":"user","metadata":{"n":%d}}' % 2**70).metadata == {"n": 2**70}


def test_a_counter_past_64_bits_is_still_refused_by_a_resume() -> None:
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

    target = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65536)),
        llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore())
    snapshot = copy.deepcopy(target.snapshot())
    snapshot["turn_count"] = 2**70
    with pytest.raises(ValueError, match="turn_count"):
        asyncio.run(target.resume_from_snapshot(snapshot))
