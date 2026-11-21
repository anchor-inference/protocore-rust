# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions the history-persist parity asks of the pin and of the wheel.

Run as a script it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument), plays every scenario of ``CASES`` against a recording store and
prints one JSON object: scenario name -> what the store was called with, in
order. Collected by pytest it asks nothing; ``test_window_history_persist_parity.py``
runs it twice and compares.

The store is what a host writes: ``append_messages`` and ``replace_messages``
looked up on the store instance at the moment of the write (a test may
replace either on the instance), and a host write that stamps every message
it writes in its metadata, in place, as a host labels the rows it stored.
Each call is recorded with the delta the engine handed over
(``rewritten``, ``persisted_through``, the texts of ``appended`` and of
``history``, ``session_state_changed``), the store's own calls, what raised,
and the warnings the module logged.
"""
from __future__ import annotations

import asyncio
import json
import logging
import sys
import warnings
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def _texts(messages: Any) -> list[str]:
    out = []
    for message in messages:
        blocks = [getattr(b, "text", None) for b in message.content_blocks]
        out.append(f"{message.role.value}:{'|'.join(b for b in blocks if b)}")
    return out


class Recorder(logging.Handler):
    """The module's log records, as text."""

    def __init__(self, log: list) -> None:
        super().__init__(logging.DEBUG)
        self.log = log

    def emit(self, record: logging.LogRecord) -> None:
        self.log.append(["log", record.name, record.levelname, record.getMessage(), record.exc_info is not None])


class Store:
    """A session store that writes a row per message and says what it was asked."""

    def __init__(self, log: list) -> None:
        self.log = log
        self.rows: list[str] = []

    async def append_messages(self, messages: list) -> int:
        self.log.append(["store.append", _texts(messages)])
        self.rows += _texts(messages)
        return len(messages)

    async def replace_messages(self, messages: list) -> None:
        self.log.append(["store.replace", _texts(messages)])
        self.rows = _texts(messages)


def _delta(delta: Any) -> list:
    return ["delta", delta.rewritten, delta.persisted_through, _texts(delta.appended), _texts(delta.history),
            delta.session_state_changed, type(delta.history).__name__, type(delta.appended).__name__]


def _stamp(messages: Any) -> None:
    for message in messages:
        message.metadata.setdefault("host.run_id", "run-1")


async def _write(store: Store, delta: Any) -> None:
    """The host's write: stamp what it writes, then the store's method of the moment."""
    if delta.rewritten:
        _stamp(delta.history)
        await store.replace_messages(list(delta.history))
    else:
        _stamp(delta.appended)
        await store.append_messages(list(delta.appended))


def _engine(llm: Any = None, registry: Any = None) -> Any:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
                                                  InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry)

    return QueryEngine(
        config=QueryEngineConfig(run_id="run-1", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=65_536)),
        llm_provider=llm if llm is not None else InMemoryLLMProvider(),
        tool_registry=registry if registry is not None else InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _msg(text: str, role: str = "user") -> Any:
    from protocore.contracts.types import Message, MessageRole, TextBlock

    return Message(role=MessageRole(role), content_blocks=[TextBlock(text=text)])


def _marker(engine: Any) -> Any:
    marker = engine.persisted_history_marker
    if marker is None:
        return None
    return [None if ref() is None else _texts([ref()])[0] for ref in marker]


def _persist(engine: Any, log: list) -> None:
    from protocore.runtime.history_persist import persist_history

    try:
        persist_history(engine)
    except Exception as exc:  # noqa: BLE001 - what raised is the answer
        log.append(["raised", type(exc).__name__, str(exc)])


def _sync_host(engine: Any, store: Store, log: list, *, stamp: bool) -> None:
    def delta_write(eng: Any, delta: Any) -> None:
        assert eng is engine
        log.append(_delta(delta))
        if stamp:
            _stamp(delta.history if delta.rewritten else delta.appended)

    engine.persist_history_delta = delta_write


# -- scenarios -----------------------------------------------------------------------


def case_append_rounds(log: list, stamp: bool = False) -> None:
    """A history that grows by assignment, one message a round."""
    engine = _engine()
    _sync_host(engine, Store(log), log, stamp=stamp)
    history: list = []
    for i in range(6):
        history = [*history, _msg(f"m{i}")]
        engine.history = history
        _persist(engine, log)
        log.append(["marker", _marker(engine)])
    _persist(engine, log)  # nothing changed: no call
    log.append(["epoch", engine.persisted_history_epoch])


def case_append_rounds_stamped(log: list) -> None:
    """The same, with the host stamping what it was handed, in place."""
    case_append_rounds(log, stamp=True)


def case_stamped_then_history_methods(log: list) -> None:
    """A stamped history grown by ``append``, ``extend``, ``+=`` and assignment of its own objects."""
    engine = _engine()
    _sync_host(engine, Store(log), log, stamp=True)
    engine.history = [_msg("a"), _msg("b")]
    _persist(engine, log)
    engine.history.append(_msg("c"))
    _persist(engine, log)
    engine.history.extend([_msg("d"), _msg("e")])
    _persist(engine, log)
    engine.history = list(engine.history) + [_msg("f")]
    _persist(engine, log)
    engine.history[0].metadata["edited"] = True  # a change in place is not a new message
    _persist(engine, log)
    engine.history = [*engine.history, _msg("g")]
    _persist(engine, log)
    log.append(["marker", _marker(engine)])


def case_rewrites(log: list) -> None:
    """A message replaced, the history shortened, emptied, the marker forgotten."""
    engine = _engine()
    _sync_host(engine, Store(log), log, stamp=True)
    engine.history = [_msg("a"), _msg("b"), _msg("c")]
    _persist(engine, log)
    engine.history = [_msg("A"), *list(engine.history)[1:]]
    _persist(engine, log)
    engine.history = list(engine.history)[:2]
    _persist(engine, log)
    engine.history = [*engine.history, _msg("d")]
    _persist(engine, log)
    engine.forget_persisted_history()
    log.append(["marker", _marker(engine)])
    _persist(engine, log)
    engine.history = []
    _persist(engine, log)
    _persist(engine, log)
    log.append(["marker", _marker(engine)])


def case_never_handed_over_empty(log: list) -> None:
    """An engine with nothing said and nothing stored: no call at all."""
    engine = _engine()
    _sync_host(engine, Store(log), log, stamp=False)
    _persist(engine, log)
    log.append(["marker", _marker(engine)])
    engine.note_session_state_changed()
    _persist(engine, log)
    log.append(["marker", _marker(engine)])


def case_session_state_changed(log: list) -> None:
    """A checkpoint with nothing appended is still told."""
    engine = _engine()
    _sync_host(engine, Store(log), log, stamp=False)
    engine.history = [_msg("a")]
    _persist(engine, log)
    engine.note_session_state_changed()
    log.append(["state_changed", engine.session_state_changed])
    _persist(engine, log)
    log.append(["state_changed", engine.session_state_changed])
    _persist(engine, log)


def case_store_raises(log: list) -> None:
    """A store that raises is offered the same messages again."""
    engine = _engine()
    fail = {"n": 0}

    def delta_write(eng: Any, delta: Any) -> None:
        log.append(_delta(delta))
        fail["n"] += 1
        if fail["n"] in (2, 3):
            raise RuntimeError("the store is down")
        _stamp(delta.history if delta.rewritten else delta.appended)

    engine.persist_history_delta = delta_write
    history: list = []
    for i in range(5):
        history = [*history, _msg(f"m{i}")]
        engine.history = history
        _persist(engine, log)
        log.append(["marker", _marker(engine)])


def case_store_disowns_inside(log: list) -> None:
    """A store that forgets from inside its write is believed."""
    engine = _engine()
    calls = {"n": 0}

    def delta_write(eng: Any, delta: Any) -> None:
        log.append(_delta(delta))
        calls["n"] += 1
        if calls["n"] == 2:
            eng.forget_persisted_history()

    engine.persist_history_delta = delta_write
    for i in range(4):
        engine.history = [*engine.history, _msg(f"m{i}")]
        _persist(engine, log)
        log.append(["marker", _marker(engine), engine.persisted_history_epoch])


def case_replaced_on_engine(log: list) -> None:
    """``persist_history_delta`` replaced, removed and made not callable on the engine between rounds."""
    engine = _engine()

    def first(eng: Any, delta: Any) -> None:
        log.append(["first", *_delta(delta)])

    def second(eng: Any, delta: Any) -> None:
        log.append(["second", *_delta(delta)])
        _stamp(delta.appended)

    def whole(eng: Any) -> None:
        log.append(["whole", _texts(eng.history)])

    engine.persist_history_delta = first
    engine.persist_session_history = whole
    for i, change in enumerate(("keep", "second", "keep", "drop", "keep", "none", "both-gone", "first")):
        if change == "second":
            engine.persist_history_delta = second
        elif change == "drop":
            del engine.persist_history_delta
        elif change == "none":
            engine.persist_session_history = None
        elif change == "both-gone":
            del engine.persist_session_history
        elif change == "first":
            engine.persist_history_delta = first
        engine.history = [*engine.history, _msg(f"m{i}")]
        _persist(engine, log)
        log.append(["has", hasattr(engine, "persist_history_delta"), hasattr(engine, "persist_session_history")])


def case_persister_subclass(log: list) -> None:
    """A ``HistoryPersister`` that overrides only the full write gets every hand-over whole."""
    from protocore.runtime.history_persist import HistoryPersister

    class Whole(HistoryPersister):
        def persist_session_history(self, engine: Any) -> None:
            log.append(["whole", _texts(engine.history)])

    engine = _engine()
    persister = Whole()
    engine.persist_history_delta = persister.persist_history_delta
    for i in range(3):
        engine.history = [*engine.history, _msg(f"m{i}")]
        _persist(engine, log)
    try:
        HistoryPersister().persist_session_history(engine)
    except NotImplementedError as exc:
        log.append(["raised", type(exc).__name__, str(exc)])


async def _settle(persister: Any, log: list) -> None:
    from protocore.runtime.history_persist import HistoryPersistError

    try:
        await persister.flush()
        log.append(["flush", "ok"])
    except HistoryPersistError as exc:
        log.append(["flush", type(exc).__name__, str(exc), type(exc.__cause__).__name__])


def case_ordered_dropped_round_written_by_next(log: list) -> None:
    """Hand-overs outrunning the writes; the 20th write fails; the rounds after it repair it."""
    from protocore.runtime.history_persist import OrderedHistoryPersister

    async def main() -> None:
        engine = _engine()
        store = Store(log)
        persister = OrderedHistoryPersister(lambda delta: _write(store, delta))
        persister.attach(engine)
        real_append = store.append_messages
        calls = {"n": 0}

        async def flaky(messages: list) -> int:
            calls["n"] += 1
            if calls["n"] == 20:
                log.append(["store.append.raises", _texts(messages)])
                raise RuntimeError("the store is down")
            return await real_append(messages)

        store.append_messages = flaky  # replaced on the instance
        history: list = []
        for i in range(30):
            history = [*history, _msg(f"m{i}")]
            engine.history = history
            _persist(engine, log)
            await asyncio.sleep(0)  # the next round hands over before the last one's write has run
        await _settle(persister, log)
        log.append(["append_calls", calls["n"]])
        log.append(["rows", store.rows])
        log.append(["behind", persister.behind, persister.pending])
        engine.history = [*engine.history, _msg("after")]
        _persist(engine, log)
        await _settle(persister, log)
        log.append(["rows", store.rows])

    asyncio.run(main())


def case_ordered_last_round_repaired(log: list) -> None:
    """The failing write is the last hand-over: no round follows it to carry the repair."""
    from protocore.runtime.history_persist import OrderedHistoryPersister

    async def main() -> None:
        engine = _engine()
        store = Store(log)
        persister = OrderedHistoryPersister(lambda delta: _write(store, delta), name="persist:s")
        persister.attach(engine)
        engine.history = [_msg("a")]
        _persist(engine, log)
        await _settle(persister, log)
        real_append = store.append_messages
        failed = {"n": 0}

        async def once(messages: list) -> int:
            failed["n"] += 1
            if failed["n"] == 1:
                log.append(["store.append.raises", _texts(messages)])
                raise RuntimeError("the store is down")
            return await real_append(messages)

        store.append_messages = once
        engine.history = [*engine.history, _msg("b")]
        _persist(engine, log)
        await _settle(persister, log)
        log.append(["append_calls", failed["n"]])
        log.append(["rows", store.rows])
        log.append(["behind", persister.behind, persister.pending, _marker(engine)])

    asyncio.run(main())


def case_ordered_store_refuses_everything(log: list) -> None:
    """A store refusing every write: one repair, then the flush says the store is behind."""
    from protocore.runtime.history_persist import OrderedHistoryPersister

    async def main() -> None:
        engine = _engine()
        store = Store(log)
        persister = OrderedHistoryPersister(lambda delta: _write(store, delta))
        persister.attach(engine)
        engine.history = [_msg("a")]
        _persist(engine, log)
        await _settle(persister, log)

        async def down(messages: list) -> None:
            log.append(["store.down", _texts(messages)])
            raise RuntimeError("the store is down")

        store.append_messages = down
        store.replace_messages = down
        engine.history = [*engine.history, _msg("b")]
        _persist(engine, log)
        await _settle(persister, log)
        log.append(["behind", persister.behind, _marker(engine)])
        del store.append_messages, store.replace_messages  # the class's methods again
        engine.history = [*engine.history, _msg("c")]
        _persist(engine, log)
        await _settle(persister, log)
        log.append(["rows", store.rows, persister.behind])

    asyncio.run(main())


def case_ordered_cancel(log: list) -> None:
    """A shutdown that cancels the queued writes leaves the store behind, and the flush says so."""
    from protocore.runtime.history_persist import OrderedHistoryPersister

    async def main() -> None:
        engine = _engine()
        store = Store(log)
        persister = OrderedHistoryPersister(lambda delta: _write(store, delta))
        persister.attach(engine)
        for i in range(3):
            engine.history = [*engine.history, _msg(f"m{i}")]
            _persist(engine, log)
        log.append(["pending", persister.pending])
        persister.cancel()
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        log.append(["behind", persister.behind, _marker(engine)])
        await _settle(persister, log)
        log.append(["rows", store.rows])

    asyncio.run(main())


def case_turns(log: list) -> None:
    """Real turns hand over through the host's write, which stamps the messages it wrote."""
    from protocore.tests_support.adapters import InMemoryLLMProvider

    llm = InMemoryLLMProvider()
    for i in range(3):
        llm.queue_response(text=f"answer {i}")
    engine = _engine(llm)
    _sync_host(engine, Store(log), log, stamp=True)

    async def main() -> None:
        for i in range(3):
            if i:
                engine.rearm()
            async for _ in engine.run(_msg(f"question {i}")):
                pass
            log.append(["after-turn", _texts(engine.history), _marker(engine)])
        engine.history = [*engine.history, _msg("host note")]
        _persist(engine, log)

    asyncio.run(main())


def case_tool_rounds_ordered(log: list) -> None:
    """Two turns of tool rounds through an ordered persister: what is handed over, and when."""
    from protocore import ToolContext, ToolResult, tool
    from protocore.runtime.history_persist import OrderedHistoryPersister
    from protocore.tests_support.adapters import InMemoryLLMProvider, InMemoryToolRegistry

    @tool(name="add", description="Add two integers.")
    async def add(context: ToolContext, a: int, b: int) -> ToolResult:
        return ToolResult(tool_call_id="x", content=str(a + b))

    llm = InMemoryLLMProvider()
    for turn in range(2):
        for i in range(3):
            llm.queue_tool_call_response(tool_call_id=f"call_{turn}_{i}", tool_name="add",
                                         tool_input={"a": i, "b": 1})
        llm.queue_response(text=f"done {turn}")
    registry = InMemoryToolRegistry()
    registry.register(add())
    engine = _engine(llm, registry)

    async def main() -> None:
        store = Store(log)
        persister = OrderedHistoryPersister(lambda delta: _write(store, delta))
        persister.attach(engine)
        for turn in range(2):
            if turn:
                engine.rearm()
            async for _ in engine.run(_msg(f"go {turn}")):
                pass
            await _settle(persister, log)
            log.append(["rows", len(store.rows), len(engine.history), persister.behind])
            log.append(["roles", [row.split(":", 1)[0] for row in store.rows]])

    asyncio.run(main())


CASES = {name[len("case_"):]: fn for name, fn in sorted(globals().items()) if name.startswith("case_")}


def main() -> int:
    answers: dict[str, Any] = {}
    module_logger = logging.getLogger("protocore.runtime.history_persist")
    module_logger.setLevel(logging.DEBUG)
    module_logger.propagate = False
    for name, case in CASES.items():
        log: list = []
        handler = Recorder(log)
        module_logger.addHandler(handler)
        try:
            case(log)
        except Exception as exc:  # noqa: BLE001 - a scenario that died says how
            log.append(["died", type(exc).__name__, str(exc)])
        finally:
            module_logger.removeHandler(handler)
        answers[name] = log
    print(json.dumps(answers))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
