# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The snapshot input budget is spent before anything is copied for it.

``resume_from_snapshot`` counts the mapping the host handed over before the
schema migration copies it (every top-level key, known or not) and, for a
payload of an older version, every field the upcasters rebuild; a
container's length is held to what is left of the budget before any of its
items is read. A refused snapshot therefore costs no more memory than the
budget allows, measured here as the growth of the process's peak resident
set (``VmHWM``, reset through ``/proc/self/clear_refs``) across the refused
call. The conversion itself is a loop, not a recursion: a field nested to
the limit resumes, and is read back by ``snapshot()``, on a host thread of
256, 128 or 64 KiB of stack, in a debug build as in a release one; so do
the engine's construction and a turn.
"""
from __future__ import annotations

import asyncio
import collections.abc
import dataclasses
import os
import subprocess
import sys
import textwrap
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import test_resume_counter_range_probe as probe  # noqa: E402

sys.path.remove(str(Path(__file__).parent))

#: How much the peak resident set may grow across a refused resume.
_PEAK_GROWTH_LIMIT_KIB = 16 * 1024

_MEASURE = """
import asyncio, os, sys
sys.path.insert(0, {tests!r})
import test_resume_counter_range_probe as probe

def _kib(name):
    with open("/proc/self/status") as status:
        for line in status:
            if line.startswith(name + ":"):
                return int(line.split()[1])
    raise AssertionError(name)

def refused_growth(engine, snapshot):
    # The coroutine reads the snapshot at its first step, as the pin's does:
    # the loop that steps it is made before the measurement.
    loop = asyncio.new_event_loop()
    with open("/proc/self/clear_refs", "w") as refs:
        refs.write("5")
    before = _kib("VmRSS")
    try:
        loop.run_until_complete(engine.resume_from_snapshot(snapshot))
    except ValueError as exc:
        print("refused", exc)
    else:
        print("accepted")
    print("growth_kib", _kib("VmHWM") - before)
"""


def _child(code: str, **env: str) -> list[str]:
    script = _MEASURE.format(tests=str(Path(__file__).parent)) + textwrap.dedent(code)
    out = subprocess.run(
        [sys.executable, "-P", "-c", script],
        capture_output=True,
        text=True,
        timeout=600,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1", **env},
    )
    assert out.returncode == 0, (out.returncode, out.stderr[-3000:])
    return out.stdout.splitlines()


def _growth(lines: list[str]) -> int:
    (line,) = [line for line in lines if line.startswith("growth_kib ")]
    return int(line.split()[1])


@pytest.mark.skipif(not Path("/proc/self/clear_refs").exists(), reason="needs Linux /proc")
def test_unknown_top_level_keys_are_counted_before_the_migration_copies_them() -> None:
    lines = _child(
        """
        snapshot = probe._base()
        for index in range(3_000_000):
            snapshot[f"future_{index}"] = index
        refused_growth(probe._engine(), snapshot)
        """,
        PROTOCORE_SNAPSHOT_MAX_VALUES="100000",
    )
    assert lines[0].startswith("refused the snapshot is refused: its top level (3000"), lines
    assert "PROTOCORE_SNAPSHOT_MAX_VALUES" in lines[0]
    assert _growth(lines) < _PEAK_GROWTH_LIMIT_KIB, lines


@pytest.mark.skipif(not Path("/proc/self/clear_refs").exists(), reason="needs Linux /proc")
def test_an_older_payload_is_counted_before_the_upcasters_rebuild_it() -> None:
    lines = _child(
        """
        snapshot = probe._base()
        snapshot["schema_version"] = 4
        block = {"kind": "tool_result", "tool_call_id": "c", "content": "x"}
        snapshot["history"] = [
            {"role": "tool", "content_blocks": [dict(block) for _ in range(8)], "metadata": {}}
            for _ in range(100_000)
        ]
        refused_growth(probe._engine(), snapshot)
        """,
        PROTOCORE_SNAPSHOT_MAX_VALUES="100000",
    )
    assert lines[0].startswith("refused the snapshot is refused: field 'history' brings"), lines
    assert _growth(lines) < _PEAK_GROWTH_LIMIT_KIB, lines


@pytest.mark.skipif(not Path("/proc/self/clear_refs").exists(), reason="needs Linux /proc")
@pytest.mark.parametrize("shape", ["dict", "list", "lazy"])
def test_a_wide_container_is_refused_by_its_length_before_its_items_are_read(shape: str) -> None:
    lines = _child(
        f"""
        import collections.abc
        class Lazy(collections.abc.Sequence):
            def __len__(self):
                return 10_000_000
            def __getitem__(self, index):
                if index >= 10_000_000:
                    raise IndexError(index)
                return index
        wide = {{"dict": lambda: {{str(i): i for i in range(2_000_000)}},
                 "list": lambda: list(range(4_000_000)),
                 "lazy": Lazy}}[{shape!r}]()
        snapshot = probe._base()
        snapshot["terminal_candidate"] = {{"wide": wide}}
        refused_growth(probe._engine(), snapshot)
        """,
        PROTOCORE_SNAPSHOT_MAX_VALUES="100000",
    )
    assert lines[0].startswith(
        "refused the snapshot is refused: field 'terminal_candidate' brings the snapshot past "
        "100000 values"
    ), lines
    assert _growth(lines) < _PEAK_GROWTH_LIMIT_KIB, lines


#: The host thread stacks the snapshot's depth is read at: the 256 KiB the
#: reference resumes on, and the 128 KiB and 64 KiB it also manages (the
#: default stack of a musl thread is 128 KiB). On 64 KiB the package is
#: imported before the thread starts: importing it there takes 68 KiB in a
#: debug build (the module's initialisation runs the Python sources it
#: carries under debug frames), 56 KiB in a release one and 60 KiB for the
#: reference.
_SMALL_STACKS_KIB = [
    256,
    128,
    pytest.param(
        64,
        marks=pytest.mark.skipif(
            sys.version_info >= (3, 14),
            reason="CPython 3.14's own parser overflows a 64 KiB thread, the reference's too",
        ),
    ),
]


@pytest.mark.parametrize("stack_kib", _SMALL_STACKS_KIB)
def test_a_field_nested_to_the_limit_resumes_on_a_small_host_thread(stack_kib: int) -> None:
    lines = _child(
        f"""
        import threading
        def nested(levels):
            value = 1
            for _ in range(levels - 2):
                value = [value]
            return {{"x": value}}
        outcome = []
        def body():
            for levels in (256, 257):
                snapshot = probe._base()
                snapshot["terminal_candidate"] = nested(levels)
                engine = probe._engine()
                try:
                    asyncio.run(engine.resume_from_snapshot(snapshot))
                    got = engine.snapshot()["terminal_candidate"]
                    outcome.append(f"{{levels}} resumed {{got == snapshot['terminal_candidate']}}")
                except ValueError as exc:
                    outcome.append(f"{{levels}} refused {{exc}}")
        if {stack_kib} < 128:
            probe._engine()
        threading.stack_size({stack_kib} * 1024)
        thread = threading.Thread(target=body)
        thread.start()
        thread.join()
        print("\\n".join(outcome))
        """
    )
    assert lines[0] == "256 resumed True", lines
    assert lines[1] == (
        "257 refused the snapshot is refused: field 'terminal_candidate' nests deeper than 256 "
        "levels (the limit is set by PROTOCORE_SNAPSHOT_MAX_DEPTH)"
    ), lines


@pytest.mark.parametrize("stack_kib", _SMALL_STACKS_KIB)
def test_an_engine_is_built_runs_a_turn_and_snapshots_on_a_small_host_thread(
    stack_kib: int,
) -> None:
    lines = _child(
        f"""
        import threading
        from protocore.contracts.types import Message, MessageRole, TextBlock
        outcome = []
        async def turn(engine):
            message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="hello")])
            return [type(event).__name__ async for event in engine.run(message)]
        def body():
            engine = probe._engine()
            names = asyncio.run(turn(engine))
            snapshot = engine.snapshot()
            outcome.append(f"{{len(names) > 0}} {{snapshot['state']}} {{len(snapshot['history'])}}")
        if {stack_kib} < 128:
            probe._engine()
        threading.stack_size({stack_kib} * 1024)
        thread = threading.Thread(target=body)
        thread.start()
        thread.join()
        print("\\n".join(outcome))
        """
    )
    assert lines == ["True completed 2"], lines


def test_the_depth_limit_may_be_lowered_and_not_raised(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("PROTOCORE_SNAPSHOT_MAX_DEPTH", "100000")
    with pytest.raises(ValueError, match="PROTOCORE_SNAPSHOT_MAX_DEPTH=100000 is past 256"):
        asyncio.run(probe._engine().resume_from_snapshot(probe._base()))


@dataclasses.dataclass
class _Pair:
    a: int = 1
    b: str = "x"


class _Seq(collections.abc.Sequence):  # type: ignore[type-arg]
    def __len__(self) -> int:
        return 2

    def __getitem__(self, index: Any) -> Any:
        if index >= 2:
            raise IndexError(index)
        return [10, 20][index]


class _Map(collections.abc.Mapping):  # type: ignore[type-arg]
    def __len__(self) -> int:
        return 1

    def __iter__(self) -> Any:
        return iter(["k"])

    def __getitem__(self, key: Any) -> Any:
        return 5


class _Int(int):
    pass


class _Str(str):
    pass


#: What a value under a field the engine keeps verbatim reads as, recorded on
#: the conversion the binding used before (``pythonize``): the iterative
#: conversion keeps every outcome.
_CONVERSIONS: list[tuple[str, Any, Any]] = [
    ("none", None, None),
    ("bool", True, True),
    ("int", 5, 5),
    ("negative", -5, -5),
    ("i64 max", 2**63 - 1, 2**63 - 1),
    ("u64 max", 2**64 - 1, 2**64 - 1),
    ("2**64", 2**64, "JSON number out of range"),
    ("below i64", -(2**63) - 1, "JSON number out of range"),
    ("float", 1.5, 1.5),
    ("nan", float("nan"), None),
    ("inf", float("inf"), None),
    ("str", "ab", "ab"),
    ("str subclass", _Str("q"), "q"),
    ("int subclass", _Int(7), 7),
    ("bytes", b"ab", "invalid type: byte array, expected any valid JSON value"),
    (
        "bytearray",
        bytearray(b"ab"),
        "unexpected type: 'bytearray' object is not an instance of 'bytes'",
    ),
    ("tuple", (1, 2), [1, 2]),
    ("list", [1, [2]], [1, [2]]),
    ("set", {3}, [3]),
    ("frozenset", frozenset({4}), [4]),
    ("sequence", _Seq(), [10, 20]),
    ("mapping", _Map(), {"k": 5}),
    ("dataclass", _Pair(), {"a": 1, "b": "x"}),
    ("int key", {1: 2}, "unexpected type: 'int' object is not an instance of 'str'"),
    ("object", object(), "unsupported type object"),
    ("surrogate", "\ud800", "UnicodeEncodeError: 'utf-8' codec can't encode character"),
]


@pytest.mark.parametrize(("name", "value", "expected"), _CONVERSIONS, ids=[c[0] for c in _CONVERSIONS])
def test_each_kind_of_value_converts_as_it_did(name: str, value: Any, expected: Any) -> None:
    snapshot = probe._base()
    snapshot["terminal_candidate"] = {"x": value}
    engine = probe._engine()
    if isinstance(expected, str) and name not in ("str", "str subclass"):
        with pytest.raises(ValueError) as caught:
            asyncio.run(engine.resume_from_snapshot(snapshot))
        assert str(caught.value).startswith(
            f"the snapshot is not JSON: field 'terminal_candidate': {expected}"
        ), caught.value
        return
    asyncio.run(engine.resume_from_snapshot(snapshot))
    assert engine.snapshot()["terminal_candidate"] == {"x": expected}
