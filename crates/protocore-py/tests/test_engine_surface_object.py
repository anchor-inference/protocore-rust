# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The engine as a Python object: config, ports, host attributes, stop()."""
from __future__ import annotations

import asyncio
import copy
import dataclasses
import inspect

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.runtime.query_engine import (
    REASONING_EFFORTS,
    RUN_MODES,
    QueryEngine,
    QueryEngineConfig,
)
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _config(**overrides):
    fields = {
        "run_id": "run-1",
        "tenant_id": "t",
        "session_id": "s",
        "model_name": "m",
        "rc": LoopConstants(model_context_window=4096),
    }
    fields.update(overrides)
    return QueryEngineConfig(**fields)


def _engine(**overrides) -> QueryEngine:
    return QueryEngine(
        config=_config(),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
        **overrides,
    )


def test_engine_class_is_the_native_core() -> None:
    assert rs.QueryEngineCore in QueryEngine.__mro__
    assert QueryEngine.__module__ == "protocore.runtime.query_engine"
    assert inspect.isasyncgenfunction(QueryEngine.run)
    assert RUN_MODES == ("direct", "deep")
    assert "ultra" in REASONING_EFFORTS


def test_config_is_a_frozen_dataclass() -> None:
    cfg = _config()
    assert dataclasses.is_dataclass(cfg)
    assert dataclasses.fields(QueryEngineConfig)[0].name == "run_id"
    assert cfg.root_run_id == "run-1"
    with pytest.raises(dataclasses.FrozenInstanceError):
        cfg.run_mode = "deep"
    object.__setattr__(cfg, "run_mode", "deep")
    assert cfg.run_mode == "deep"
    assert cfg.__dict__["run_mode"] == "deep"
    changed = dataclasses.replace(cfg, model_name="other")
    assert changed.model_name == "other" and changed.run_id == "run-1"
    assert changed != cfg and _config() == _config()
    # The pin keeps tool_group_loads as a mappingproxy: no hash, no copy.
    with pytest.raises(TypeError):
        hash(_config())
    with pytest.raises(TypeError):
        copy.deepcopy(_config())
    shallow = copy.copy(_config())
    assert shallow == _config() and shallow is not _config()
    with pytest.raises(ValueError, match="run_mode must be one of"):
        _config(run_mode="sideways")
    with pytest.raises(ValueError, match="parent_run_id and subagent_id"):
        _config(root_run_id="root", parent_run_id="p")


def test_ports_are_reassignable_and_keep_identity() -> None:
    engine = _engine()
    other = InMemoryLLMProvider()
    engine.llm = other
    assert engine.llm is other
    assert engine.compaction_llm is not other  # bound at construction, as on the pin
    assert engine.tool_safety_policies is None
    engine.background_pool = None
    assert engine.background_pool is None
    assert engine.rc is engine.config.rc


def test_compaction_provider_and_providers_are_exclusive() -> None:
    with pytest.raises(ValueError, match="not both"):
        _engine(compaction_provider=InMemoryLLMProvider(), compaction_providers=[object()])


def test_host_attributes_set_and_clear_their_bit() -> None:
    engine = _engine()
    assert engine._host_attr_mask == 0
    with pytest.raises(AttributeError):
        engine.persist_history_delta  # noqa: B018 - absent until the host sets it

    async def persist(*_a, **_k):
        return None

    engine.persist_history_delta = persist
    assert engine.persist_history_delta is persist
    assert engine._host_attr_mask != 0
    del engine.persist_history_delta
    assert engine._host_attr_mask == 0
    engine.anything_else = 1
    assert engine.anything_else == 1


def test_unbuilt_member_names_itself() -> None:
    engine = _engine()
    with pytest.raises(rs.UnbuiltError, match="QueryEngine.snapshot"):
        engine.snapshot  # noqa: B018
    with pytest.raises(AttributeError):
        engine.not_a_member_of_the_engine  # noqa: B018


async def test_stop_from_the_driving_task_only_sets_the_flag() -> None:
    engine = _engine()
    engine._current_turn_task = asyncio.current_task()
    engine.stop()
    assert engine.stop_requested is True
    assert engine._stop_requested.is_set()
    await asyncio.sleep(0)  # no cancellation was delivered to this task
    engine._current_turn_task = None
    assert engine._current_turn_task is None


async def test_stop_from_another_task_cancels_the_driving_task() -> None:
    engine = _engine()
    started = asyncio.Event()

    async def stuck() -> None:
        engine._current_turn_task = asyncio.current_task()
        started.set()
        await asyncio.sleep(30)

    task = asyncio.ensure_future(stuck())
    await started.wait()
    engine.stop()
    with pytest.raises(asyncio.CancelledError):
        await task


async def test_stop_requested_wait_wakes_a_waiter() -> None:
    engine = _engine()
    waiter = asyncio.ensure_future(engine._stop_requested.wait())
    await asyncio.sleep(0)
    assert not waiter.done()
    engine.stop()
    assert await asyncio.wait_for(waiter, 1.0) is True
    engine._stop_requested.clear()
    assert engine.stop_requested is False


async def test_run_admits_natively() -> None:
    engine = _engine()
    gen = engine.run(None)
    assert inspect.isasyncgen(gen)
    with pytest.raises(ValueError, match="non-empty history"):
        await gen.__anext__()
    assert engine.turn_count == 0


async def test_run_drives_natively_with_the_consumer_as_the_turn_task() -> None:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    engine = _engine()
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hi")])
    before = rs.runtime_info()["drives_native"]
    seen = []
    # The closing snapshot after a model round still waits for fields the
    # native round does not record; everything up to it is the native drive.
    with pytest.raises(rs.UnbuiltError, match="snapshot"):
        async for event in engine.run(message):
            seen.append(str(event.type))
            assert engine._current_turn_task is asyncio.current_task()
            engine.stop()  # from the driving task: the flag only
    assert seen[:2] == ["state_changed", "hook_fired"]
    assert engine.stop_requested is True
    assert engine.turn_count == 1
    assert engine._current_turn_task is None
    assert rs.runtime_info()["drives_native"] == before + 1


def test_config_normalises_sequences() -> None:
    cfg = _config(loaded_tool_groups=["a"], trimmed_tool_result_ids=["x"])
    assert cfg.loaded_tool_groups == ("a",)
    assert cfg.trimmed_tool_result_ids == ("x",)
    with pytest.raises(TypeError):
        cfg.tool_group_loads["g"] = "eager"
