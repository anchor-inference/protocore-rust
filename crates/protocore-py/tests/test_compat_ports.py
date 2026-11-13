# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Host objects as ports, driven by a native turn of a stub engine.

``_TestEngine`` keeps its ports the way the engine does - in an
``ArcSwap<Ports>``, read at each call - and runs a scripted native turn
that calls them through the adapters. Every host object here is a plain
Python object answering by duck typing.
"""
from __future__ import annotations

import asyncio
import contextvars
import threading
import types

import pytest

import protocore.native as native
from protocore._rs import native as ext
from protocore.native import run_generator

_TestEngine = getattr(ext, "_TestEngine", None)
pytestmark = pytest.mark.skipif(_TestEngine is None, reason="needs a wheel built with rt-testing")

TENANT = "tenant-stub"


class Anything:
    """A host object with no methods: a slot the script does not call."""


class Blobs:
    def __init__(self, known=(), tag="a"):
        self.known = set(known)
        self.tag = tag
        self.calls: list[tuple] = []

    async def exists(self, tenant_id, ref):
        self.calls.append(("exists", tenant_id, ref, asyncio.current_task()))
        await asyncio.sleep(0)
        return ref in self.known


class Llm:
    def __init__(self):
        self.calls: list[tuple] = []

    def count_tokens(self, text, model=None):
        self.calls.append((text, model, asyncio.current_task() if _loop_running() else None,
                           threading.get_ident(), VAR.get()))
        return len(text)


VAR: contextvars.ContextVar[str] = contextvars.ContextVar("compat_var", default="unset")


def _loop_running() -> bool:
    try:
        asyncio.get_running_loop()
    except RuntimeError:
        return False
    return True


def engine(**slots):
    base = {k: Anything() for k in ("llm", "tools", "events", "hooks", "skills", "blobs")}
    base.update({k: v for k, v in slots.items() if k in base})
    e = _TestEngine(**base)
    for k, v in slots.items():
        if k not in base:
            e.set(k, v)
    return e


def run(e, script):
    return run_generator(None, types.SimpleNamespace(open=lambda: e.open_turn(list(script))))


async def collect(e, script):
    return [x async for x in run(e, script)]


# ------------------------------------------------------------- duck typing

async def test_an_async_method_of_a_host_object_runs_in_the_consumers_task():
    blobs = Blobs(known={"r1"})
    e = engine(blobs=blobs)
    me = asyncio.current_task()
    assert await collect(e, [("exists", "r1"), ("exists", "r2")]) == [True, False]
    assert [c[:3] for c in blobs.calls] == [("exists", TENANT, "r1"), ("exists", TENANT, "r2")]
    assert all(c[3] is me for c in blobs.calls)


@pytest.mark.turn_paths("consumer", "runtime")
async def test_a_sync_method_runs_through_the_trampoline_in_the_consumers_context():
    llm = Llm()
    e = engine(llm=llm)
    VAR.set("consumer")
    before = ext.compat_info()["sync_trampoline_calls"]
    assert await collect(e, [("count_tokens", "abcd")]) == [4]
    (text, model, task, thread, var), = llm.calls
    assert (text, model) == ("abcd", None)
    assert task is asyncio.current_task()
    assert thread == threading.get_ident()
    assert var == "consumer"
    assert ext.compat_info()["sync_trampoline_calls"] == before + 1


async def test_the_engine_hands_back_the_object_it_was_given():
    blobs = Blobs()
    e = engine(blobs=blobs)
    assert e.get("blobs") is blobs
    assert e.lane("blobs") == "compat"


# ------------------------------------------------------- port reassignment

async def test_a_port_assigned_on_a_live_engine_is_seen_by_the_next_call():
    first, second = Blobs(known={"r"}), Blobs(known=())
    e = engine(blobs=first)
    turn = run(e, [("exists", "r"), ("exists", "r"), ("exists", "r")])
    assert await turn.__anext__() is True
    e.set("blobs", second)  # engine.blobs = second, mid-turn
    assert e.get("blobs") is second
    assert await turn.__anext__() is False
    assert await turn.__anext__() is False
    await turn.aclose()
    assert len(first.calls) == 1 and len(second.calls) == 2


# ------------------------------------------------------- host exceptions

class HostFailure(Exception):
    pass


async def test_an_exception_of_an_async_host_method_reaches_the_consumer_as_itself():
    raised = HostFailure("boom")

    class Failing:
        async def exists(self, tenant_id, ref):
            raise raised

    with pytest.raises(HostFailure) as info:
        await collect(engine(blobs=Failing()), [("exists", "x")])
    assert info.value is raised


async def test_an_exception_of_a_sync_host_method_reaches_the_consumer_as_itself():
    raised = HostFailure("sync boom")

    class Failing:
        def count_tokens(self, text, model=None):
            raise raised

    with pytest.raises(HostFailure) as info:
        await collect(engine(llm=Failing()), [("count_tokens", "x")])
    assert info.value is raised


async def test_a_missing_method_is_the_hosts_attribute_error():
    with pytest.raises(AttributeError):
        await collect(engine(), [("exists", "x")])


# ------------------------------------------------------------ thread_safe

@pytest.mark.turn_paths("consumer", "runtime")
async def test_a_thread_safe_object_is_called_on_a_worker_in_a_copy_of_the_consumers_context(turn_path):
    seen = []

    class Counter:
        def count_tokens(self, text, model=None):
            seen.append((threading.get_ident(), VAR.get()))
            VAR.set("written by the host")
            return 7

    VAR.set("consumer value")
    llm = native.thread_safe(Counter())
    before = ext.compat_info()["sync_thread_safe_calls"]
    assert await collect(engine(llm=llm), [("count_tokens", "a"), ("count_tokens", "b")]) == [7, 7]
    assert ext.compat_info()["sync_thread_safe_calls"] == before + 2
    # On the thread that polls the turn: a worker, or the loop's own when
    # the consumer polls.
    on_the_loop = [thread == threading.get_ident() for thread, _ in seen]
    assert on_the_loop == [turn_path == "consumer"] * 2
    assert [v for _, v in seen] == ["consumer value", "consumer value"]
    # What the method wrote stays in its copy.
    assert VAR.get() == "consumer value"


async def test_drives_calling_one_thread_safe_object_at_once_keep_their_own_contexts():
    from protocore import _rs

    seen = []

    class Counter:
        def count_tokens(self, text, model=None):
            seen.append((text, VAR.get()))
            return 1

    llm = native.thread_safe(Counter())

    async def drive(tag):
        VAR.set(tag)
        script = []
        for i in range(3):
            script += [("count_tokens", f"{tag}{i}"), ("exists", "r")]
        return await collect(engine(llm=llm, blobs=Blobs()), script)

    before = _rs.runtime_info()["inline_host_calls"]
    await asyncio.gather(drive("a"), drive("b"))
    inline = _rs.runtime_info()["inline_host_calls"] - before
    assert sorted(seen) == sorted([(f"{t}{i}", t) for t in "ab" for i in range(3)])
    # Only the six `exists` calls go through the trampoline: neither drive
    # takes its copy of the context there, nor again after the other drive
    # called the object.
    assert inline == 6


def test_thread_safe_marks_a_class_and_returns_it():
    @native.thread_safe
    class Marked:
        pass

    assert Marked().__protocore_thread_safe__ is True


def test_thread_safe_marks_an_object_without_a_dict():
    class Slotted:
        __slots__ = ()

    obj = Slotted()
    assert native.thread_safe(obj) is obj


# ------------------------------------------------------------- the prompts

async def test_a_host_prompt_provider_renders_through_the_trampoline():
    class Prompts:
        def render(self, name, context=None):
            return f"<{name}:{context}>"

    assert await collect(engine(prompts=Prompts()), [("render", "leader")]) == ["<leader:None>"]


async def test_a_host_content_scanner_answers_none_or_a_reason():
    class Scanner:
        def scan(self, text):
            return "secret" if "key" in text else None

    e = engine(scanner=Scanner())
    assert await collect(e, [("scan", "hello"), ("scan", "a key")]) == [None, "secret"]


# --------------------------------------------------------- every protocol

@pytest.mark.parametrize("protocol", __import__("protocore._rs.compat", fromlist=["x"]).port_protocols())
def test_any_object_becomes_a_compat_port_of_any_protocol(protocol):
    assert ext._classify(protocol, Anything()) == "compat"
