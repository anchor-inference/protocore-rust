# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host's session store behind ``OrderedHistoryPersister``: rounds are appends, a lost round is repaired.

The store writes a row per message. Its ``append_messages`` is looked up on
the store instance when a write runs, so a test replaces it on the instance
(``store.append_messages = flaky``), as a host's own tests do. The host's
write stamps every message it stores in its metadata, in place: the engine
must still take the stamped objects for the ones it handed over, and tell
the next round as an append rather than as a rewrite of everything.
"""
from __future__ import annotations

import asyncio
from typing import Any

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.history_persist import HistoryDelta, OrderedHistoryPersister, persist_history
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
            run_id="run-1", tenant_id="t", session_id="s", model_name="m",
            rc=LoopConstants(model_context_window=65_536),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _msg(text: str) -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])


def _text(message: Message) -> str:
    return "".join(getattr(b, "text", "") for b in message.content_blocks)


class Store:
    """Rows of one session; the generation changes only when the history is replaced."""

    def __init__(self) -> None:
        self.rows: list[str] = []
        self.generation = 0
        self.replaced = 0

    async def append_messages(self, messages: list[Message]) -> int:
        self.rows += [_text(m) for m in messages]
        return len(messages)

    async def replace_messages(self, messages: list[Message]) -> None:
        self.rows = [_text(m) for m in messages]
        self.generation += 1
        self.replaced += 1


def _persister(store: Store) -> OrderedHistoryPersister:
    async def write(delta: HistoryDelta) -> None:
        written = delta.history if delta.rewritten else delta.appended
        for message in written:
            message.metadata.setdefault("host.run_id", "run-1")  # the host labels what it stored
        if delta.rewritten:
            await store.replace_messages(list(delta.history))
        else:
            await store.append_messages(list(delta.appended))

    return OrderedHistoryPersister(write, name="persist:s")


def _attach(engine: QueryEngine, store: Store) -> OrderedHistoryPersister:
    persister = _persister(store)
    persister.attach(engine)
    return persister


@pytest.mark.asyncio
async def test_a_round_writes_only_what_it_added() -> None:
    engine, store = _engine(), Store()
    persister = _attach(engine, store)
    handed: list[HistoryDelta] = []
    inner = engine.persist_history_delta

    def spy(eng: Any, delta: HistoryDelta) -> None:
        handed.append(delta)
        inner(eng, delta)

    engine.persist_history_delta = spy
    engine.history = [_msg(f"m{i}") for i in range(4)]
    persist_history(engine)
    for i in range(4, 8):
        engine.history = [*engine.history, _msg(f"m{i}")]
        persist_history(engine)
        await asyncio.sleep(0)
    await persister.flush()
    assert [d.rewritten for d in handed] == [True, False, False, False, False]
    assert [[_text(m) for m in d.appended] for d in handed[1:]] == [[f"m{i}"] for i in range(4, 8)]
    assert [d.persisted_through for d in handed] == [0, 4, 5, 6, 7]
    assert store.rows == [f"m{i}" for i in range(8)]
    assert store.replaced == 1, "a round rewrote the whole history"


@pytest.mark.asyncio
async def test_a_round_the_store_dropped_is_written_by_the_next_one() -> None:
    """Hand-overs outrunning the writes: the repair does not wait for one more round arriving late."""
    engine, store = _engine(), Store()
    persister = _attach(engine, store)
    real_append = store.append_messages
    calls = {"n": 0}

    async def flaky(messages: list[Message]) -> int:
        calls["n"] += 1
        if calls["n"] == 20:
            raise RuntimeError("the store is down")
        return await real_append(messages)

    store.append_messages = flaky  # type: ignore[method-assign]
    history: list[Message] = []
    for i in range(30):
        history = [*history, _msg(f"m{i}")]
        engine.history = history
        persist_history(engine)
        await asyncio.sleep(0)  # the next round hands over before the last one's write has run
    await persister.flush()
    assert calls["n"] >= 20, "the failing write never fired"
    assert store.rows == [f"m{i}" for i in range(30)], "the round the store dropped is missing"
    assert not persister.behind
    # The repair wrote the history whole; the rounds after it are appends again.
    assert store.replaced == 3
    engine.history = [*engine.history, _msg("after")]
    persist_history(engine)
    await persister.flush()
    assert store.replaced == 3 and store.rows[-1] == "after"


@pytest.mark.asyncio
async def test_the_last_round_of_a_run_is_repaired_with_nothing_following_it() -> None:
    """The failing write is the last hand-over of the run: no round follows it to carry the repair."""
    engine, store = _engine(), Store()
    persister = _attach(engine, store)
    engine.history = [_msg("a")]
    persist_history(engine)
    await persister.flush()

    real_append = store.append_messages
    failed = {"n": 0}

    async def once(messages: list[Message]) -> int:
        failed["n"] += 1
        if failed["n"] == 1:
            raise RuntimeError("the store is down")
        return await real_append(messages)

    store.append_messages = once  # type: ignore[method-assign]
    engine.history = [*engine.history, _msg("b")]
    persist_history(engine)
    await persister.flush()
    assert failed["n"] == 1, "the failing write never fired"
    assert store.rows == ["a", "b"], "the last round stayed missing"
    assert not persister.behind
    assert store.replaced == 2
