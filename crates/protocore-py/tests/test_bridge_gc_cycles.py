# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A reference cycle through a native object is collected, as the pin's is.

The pin's classes are plain Python: dataclasses, models, coroutines and the
test adapters are containers of the cyclic collector, so a cycle that runs
through one (a host object kept in a field that refers back to the object
holding it) goes at the next ``gc.collect()``. A native class is a container
of the collector only if it says what it holds (``__traverse__``, see
``crates/protocore-py/src/gc.rs``). Each case below builds such a cycle
through one native class and drops it: the host object of the cycle must be
gone after one collection.

A traversal that panics does not take the interpreter down: the panic is
caught, that object's remaining references are left unvisited, and the
collection goes on (run in a child process, so an abort would show as its
exit status rather than end this run).
"""
from __future__ import annotations

import asyncio
import gc
import re
import subprocess
import sys
import textwrap
import weakref
from collections.abc import Callable
from pathlib import Path

import pytest

import protocore._rs.native as native

pytestmark = pytest.mark.turn_paths("consumer")


class _Host:
    """A host object: what a field holds, and what refers back."""


class _HostStr(str):
    """A string field's value that can refer back (a ``str`` subclass)."""


def _assert_collected(make: Callable[[], weakref.ref]) -> None:
    gc.collect()
    # No collection runs while the cycle is made: the host object must be
    # alive (kept by the cycle) when it is handed back.
    gc.disable()
    try:
        ref = make()
        assert ref() is not None, "the case lost its host object before the collection"
    finally:
        gc.enable()
    gc.collect()
    assert ref() is None, "the cycle through the native object was not collected"


# --- one case per class (or family of classes) --------------------------------


def _native_dataclass() -> weakref.ref:
    # A frozen native dataclass: its field values are the caller's objects.
    from protocore.contracts.tool_retrieval import ToolDocument

    host = _HostStr("lookup")
    document = ToolDocument(name=host, description="d")
    host.document = document
    return weakref.ref(host)


def _post_init_dataclass() -> weakref.ref:
    # A frozen dataclass with a `__post_init__` (the reference's).
    from protocore.runtime.tool_permission import HttpDnsAllowlistPolicy

    host = _Host()
    policy = HttpDnsAllowlistPolicy(allowed_hosts=frozenset({"example.com"}), roles=host)
    assert policy.roles is host
    host.policy = policy
    return weakref.ref(host)


def _mutable_dataclass() -> weakref.ref:
    # A mutable slotted dataclass of the contracts (no `__dict__`).
    from protocore.runtime.usage_ledger import UsageRow

    host = _HostStr("r")
    row = UsageRow(seq=1, kind="llm", run_id=host, operation_id=None, input_tokens=1, output_tokens=1, success=True)
    host.row = row
    return weakref.ref(host)


def _record() -> weakref.ref:
    # A frozen record of the session compaction.
    from protocore.runtime.context.session_compaction import SummaryInput

    host = _HostStr("previous")
    record = SummaryInput(previous=host, transcript="t")
    host.record = record
    return weakref.ref(host)


def _native_model_host_field() -> weakref.ref:
    # A native model: a field the Rust value does not hold keeps the object.
    from protocore.contracts.run_state import RunScopedState
    from protocore.contracts.tools import ToolContext

    host = RunScopedState()
    context = ToolContext(run_id="r", tenant_id="t", session_id="s", run_state=host)
    assert context.run_state is host
    host.context = context
    return weakref.ref(host)


def _coroutine() -> weakref.ref:
    # A native coroutine never awaited, kept on the payload it publishes.
    from protocore.events import EventBus

    bus = EventBus()
    host = _Host()
    coroutine = bus.publish("e", host)
    host.coroutine = coroutine
    return weakref.ref(host)


def _analyzed_catalogue() -> weakref.ref:
    from protocore.contracts.tool_retrieval import ToolDocument
    from protocore.runtime.tool_retrieval import AnalyzedCatalogue

    host = _HostStr("lookup")
    catalogue = AnalyzedCatalogue([ToolDocument(name=host, description="find a record")])
    documents = catalogue.documents
    host.catalogue = catalogue
    host.documents = documents
    return weakref.ref(host)


def _engine_state_list() -> weakref.ref:
    # A list of the engine's state, after the attribute was given another
    # list: the sequence is its own plain list from then on.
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

    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", session_id="s", model_name="m",
                                 rc=LoopConstants(model_context_window=64_000)),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    rows = engine.profile_audit
    assert type(rows).__name__ == "_EngineStateList"
    engine.profile_audit = []
    host = _Host()
    rows.append(host)
    host.rows = rows
    del engine
    return weakref.ref(host)


def _compact_checkpoint() -> weakref.ref:
    from protocore.runtime.compact_checkpoint import CompactCheckpoint

    host = _Host()
    checkpoint = CompactCheckpoint(entry_id="e", summary="s", retained_from_index=0, file_op_facts=[host])
    host.checkpoint = checkpoint
    return weakref.ref(host)


def _compaction_state() -> weakref.ref:
    from protocore.runtime.context.compaction import CompactionState

    host = _Host()
    state = CompactionState()
    state.summarised_turn_ids = {"t"}
    state.summarised_turn_ids = [host]
    host.state = state
    return weakref.ref(host)


def _token_usage() -> weakref.ref:
    from protocore.runtime.usage import TokenUsage

    class Count(int):
        pass

    host = _Host()
    count = Count(3)
    usage = TokenUsage(input_tokens=count)
    assert usage.input_tokens is count
    count.host = host
    host.usage = usage
    return weakref.ref(host)


def _upcaster_registry() -> weakref.ref:
    from protocore.contracts.snapshot import UpcasterRegistry

    registry = UpcasterRegistry(current_version=3)
    host = _Host()

    def step(data: dict) -> dict:
        return data | {"seen": host}

    registry.register(1, step)
    host.registry = registry
    return weakref.ref(host)


def _text_tool_call_guard() -> weakref.ref:
    from protocore.providers.text_tool_calls import DsmlGrammar, TextToolCallGuard

    class Grammar:
        def __init__(self) -> None:
            self.inner = DsmlGrammar()

        def __getattr__(self, name: str):  # noqa: ANN204
            return getattr(self.inner, name)

    grammar = Grammar()
    guard = TextToolCallGuard([grammar])
    grammar.guard = guard
    return weakref.ref(grammar)


def _turn_event_buffer() -> weakref.ref:
    from protocore.runtime.events.memory import InMemoryTurnEventBuffer

    buffer = InMemoryTurnEventBuffer()
    host = _Host()
    buffer.append(host)
    host.buffer = buffer
    return weakref.ref(host)


def _tool_outcome_store() -> weakref.ref:
    from protocore.contracts.tool_outcome import ToolInvocationRecord
    from protocore.runtime.tool_outcomes import InMemoryToolOutcomeStore

    store = InMemoryToolOutcomeStore()
    record = ToolInvocationRecord(invocation_id="i", tenant_id="t", run_id="r", tool_call_id="c", tool_name="T",
                                  arguments_digest="d", step=0)
    asyncio.run(store.record_started(record))
    (kept,) = asyncio.run(store.list_run("t", "r"))
    host = _Host()
    host.store = store
    kept.__dict__["host"] = host
    return weakref.ref(host)


def _incremental_partial_view() -> weakref.ref:
    from protocore.json_utils import _IncrementalPartialView

    view = _IncrementalPartialView()
    view.consume('{"a": {"b": ')
    host = _Host()
    view.pending = host
    assert view.pending is host
    host.view = view
    return weakref.ref(host)


def _test_adapter_store() -> weakref.ref:
    # A store of the test adapters: the records it keeps are the host's.
    from protocore.contracts.session import Session
    from protocore.tests_support.adapters import InMemorySessionStore

    store = InMemorySessionStore()
    session = Session(id="s", tenant_id="t")
    asyncio.run(store.create(session))
    host = _Host()
    host.store = store
    session.__dict__["host"] = host
    return weakref.ref(host)


CASES: dict[str, Callable[[], weakref.ref]] = {
    "native_dataclass": _native_dataclass,
    "post_init_dataclass": _post_init_dataclass,
    "mutable_dataclass": _mutable_dataclass,
    "record": _record,
    "native_model_host_field": _native_model_host_field,
    "coroutine": _coroutine,
    "analyzed_catalogue": _analyzed_catalogue,
    "engine_state_list": _engine_state_list,
    "compact_checkpoint": _compact_checkpoint,
    "compaction_state": _compaction_state,
    "token_usage": _token_usage,
    "upcaster_registry": _upcaster_registry,
    "text_tool_call_guard": _text_tool_call_guard,
    "turn_event_buffer": _turn_event_buffer,
    "tool_outcome_store": _tool_outcome_store,
    "incremental_partial_view": _incremental_partial_view,
    "test_adapter_store": _test_adapter_store,
}


@pytest.mark.parametrize("case", sorted(CASES))
def test_a_cycle_through_the_native_object_is_collected(case: str) -> None:
    _assert_collected(CASES[case])


# --- a panic in a traversal ----------------------------------------------------


def test_a_panic_in_a_traversal_does_not_abort_the_interpreter() -> None:
    if not hasattr(native, "_TraversePanics"):
        pytest.skip("the wheel is built without the binding's test aids (feature rt-testing)")
    child = textwrap.dedent(
        """
        import gc, weakref
        import protocore._rs.native as native

        class Host:
            pass

        before = native._traverse_panics()
        host = Host()
        host.held = native._TraversePanics(host)
        ref = weakref.ref(host)
        del host
        gc.collect()
        gc.collect()
        assert native._traverse_panics() > before, "the traversal did not run"
        # The traversal panicked before it visited the object it holds, so
        # that reference was left unvisited and the cycle is kept (the safe
        # side); the interpreter goes on collecting others.
        assert ref() is not None
        other = Host()
        other.me = other
        other_ref = weakref.ref(other)
        del other
        gc.collect()
        assert other_ref() is None
        print("survived")
        """
    )
    done = subprocess.run([sys.executable, "-c", child], capture_output=True, text=True, timeout=120)
    assert done.returncode == 0, f"exit {done.returncode}\n{done.stdout}\n{done.stderr}"
    assert done.stdout.strip() == "survived"
    assert "a traversal that panics" in done.stderr


# --- every traversal is guarded ------------------------------------------------

_SOURCE = Path(__file__).resolve().parents[1] / "src"


def test_every_traversal_of_the_binding_runs_under_the_panic_guard() -> None:
    if not _SOURCE.is_dir():
        pytest.skip("the binding's source tree is not beside its tests")
    unguarded = []
    for path in sorted(_SOURCE.rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for match in re.finditer(r"fn __traverse__\s*\(", text):
            body = text[match.end(): match.end() + 600]
            first_statement = body.split("{", 1)[1].lstrip() if "{" in body else ""
            if not re.match(r"(?:\$crate|crate)::gc::guarded\(|(?:use [^;]+;\s*)+(?:\$crate|crate)::gc::guarded\(", first_statement):
                line = text.count("\n", 0, match.start()) + 1
                unguarded.append(f"{path.relative_to(_SOURCE)}:{line}")
    assert not unguarded, "a __traverse__ whose body is not crate::gc::guarded(..): " + ", ".join(unguarded)
