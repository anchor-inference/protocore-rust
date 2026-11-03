# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Native, partial and compat lanes of a native port class.

``_TestNativeTransport`` implements ``McpTransport`` natively. An instance
takes the native lane; a Python subclass that overrides one method, or a
``monkeypatch.setattr`` of a method on the instance, sends that method - and
only that one - to the host, and the rest stay native: no inline host call
and no GIL on a runtime thread for them.
"""
from __future__ import annotations

import types

import pytest

import protocore.native as native
from protocore import _rs
from protocore._rs import native as ext
from protocore.native import run_generator

_TestEngine = getattr(ext, "_TestEngine", None)
pytestmark = pytest.mark.skipif(_TestEngine is None, reason="needs a wheel built with rt-testing")
Transport = getattr(ext, "_TestNativeTransport", None)

SCRIPT = [
    ("mcp", "open"),
    ("mcp", "negotiated", "2025-06-18"),
    ("mcp", "send", {"id": 1}),
    ("mcp", "receive"),
    ("mcp", "close"),
]


class Anything:
    pass


def engine(**slots):
    base = {k: Anything() for k in ("llm", "tools", "events", "hooks", "skills", "blobs")}
    e = _TestEngine(**base)
    for k, v in slots.items():
        e.set(k, v)
    return e


async def collect(e, script):
    turn = run_generator(None, types.SimpleNamespace(open=lambda: e.open_turn(list(script))))
    return [x async for x in turn]


def counters():
    info = ext.compat_info()
    counted = _rs.runtime_info()
    return {
        "native": info["partial_native_calls"],
        "host": info["partial_host_calls"],
        "inline": counted["inline_host_calls"],
        "gil": native.runtime_info().get("worker_gil_entries"),
    }


def delta(before, after):
    return {k: (after[k] - before[k]) if after[k] is not None else None for k in before}


async def test_a_native_instance_takes_the_native_lane_without_the_gil():
    t = Transport()
    e = engine(mcp=t)
    assert e.lane("mcp") == "native"
    before = counters()
    events = await collect(e, SCRIPT)
    d = delta(before, counters())
    assert events == [None, None, None, {"id": 1}, None]
    assert t.native_log() == ["open", "negotiated:2025-06-18", 'send:{"id":1}', "receive", "close"]
    assert d["native"] == 5 and d["host"] == 0
    assert d["inline"] == 0
    assert d["gil"] in (0, None)


async def test_a_subclass_overriding_one_method_sends_only_that_method_to_the_host():
    sent = []

    class Logged(Transport):
        async def send(self, message):
            sent.append(message)

    t = Logged()
    e = engine(mcp=t)
    assert e.lane("mcp") == "partial"
    before = counters()
    events = await collect(e, SCRIPT)
    d = delta(before, counters())
    assert sent == [{"id": 1}]
    # The four others ran natively; the native send never ran, so the
    # native receive found nothing.
    assert t.native_log() == ["open", "negotiated:2025-06-18", "receive", "close"]
    assert events == [None, None, None, {}, None]
    assert d["native"] == 4 and d["host"] == 1
    assert d["inline"] == 1
    assert d["gil"] in (0, None)


async def test_a_subclass_overriding_nothing_is_native():
    class Plain(Transport):
        def helper(self):
            return 1

    assert engine(mcp=Plain()).lane("mcp") == "native"


async def test_a_monkeypatch_on_the_instance_is_seen_by_the_next_call_and_undone(monkeypatch):
    t = Transport()
    e = engine(mcp=t)
    assert e.lane("mcp") == "native"
    received = []

    async def receive():
        received.append("host")
        return {"from": "host"}

    # Patched after the engine took the object.
    monkeypatch.setattr(t, "receive", receive)
    assert await collect(e, [("mcp", "receive")]) == [{"from": "host"}]
    assert received == ["host"]
    monkeypatch.undo()
    assert await collect(e, [("mcp", "receive")]) == [{}]
    assert received == ["host"]
    assert t.native_log() == ["receive"]


async def test_a_plain_object_with_the_same_methods_is_compat():
    class Duck:
        def __init__(self):
            self.log = []

        async def open(self):
            self.log.append("open")

        def negotiated(self, protocol_version):
            self.log.append(protocol_version)

        async def send(self, message):
            self.log.append(message)

        async def receive(self):
            return {"duck": True}

        async def close(self):
            self.log.append("close")

    d = Duck()
    e = engine(mcp=d)
    assert e.lane("mcp") == "compat"
    assert await collect(e, SCRIPT) == [None, None, None, {"duck": True}, None]
    assert d.log == ["open", "2025-06-18", {"id": 1}, "close"]
