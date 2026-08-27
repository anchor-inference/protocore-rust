# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``QueryEngine`` — the per-conversation engine instance — native.

One engine per active run; it owns the mutable per-conversation state (the
conversation, the phase machine, the compaction state, the token totals). The
turn itself is executed by :func:`protocore.runtime.query.query`, an async
iterator over this engine.

Persistence is a snapshot and a resume. The snapshot fires after every tool
result appended, every compaction completion, and every ``message_stop``.

The two coroutines below are the seam where a turn meets the host's own
awaitables: the run loop is an async iterator the host drives, and a snapshot
is written through the host's event stream. Both are stated here, next to the
engine, so the native class keeps exactly one way of reaching them.
"""
from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from typing import TYPE_CHECKING, Any

from dataclasses import FrozenInstanceError

from protocore._native.runtime.query_engine import (
    REASONING_EFFORTS,
    RUN_MODES,
    QueryEngine,
)
from protocore._native.runtime.query_engine import (
    QueryEngineConfig as _NativeQueryEngineConfig,
)


class QueryEngineConfig(_NativeQueryEngineConfig):
    """Immutable per-conversation config bound at engine construction.

    Every field, every default and every check is native; the two refusals
    below are stated here because of how the interpreter decides whether an
    attribute write is allowed at all.

    The reference declares this as a frozen dataclass. Freezing a dataclass is
    a Python-level refusal, which means the standard escape hatch —
    ``object.__setattr__`` — reaches past it, and callers use that deliberately
    to rebind a running engine's constants or its execution profile. The
    interpreter permits the hatch only when the refusal comes from a Python
    class; a type that states it natively is refused outright, hatch and all.
    So the refusal is stated here, and the engine reads what the hatch wrote.
    """

    __slots__ = ()

    def __setattr__(self, name: str, value: object) -> None:
        raise FrozenInstanceError(f"cannot assign to field {name!r}")

    def __delattr__(self, name: str) -> None:
        raise FrozenInstanceError(f"cannot delete field {name!r}")

if TYPE_CHECKING:  # pragma: no cover - typing only
    from protocore.runtime.events import TurnEvent


class _LiveMetadata(dict):
    """A turn's metadata, read out of the transcript and writing back into it.

    The conversation is held natively as one contiguous run of typed values,
    which is what lets a turn walk it without the interpreter. A message read
    out of it is therefore a fresh object, and an edit through that object
    would land nowhere.

    The reference's transcript is a list of the very messages the engine holds,
    and callers edit a turn's metadata in place through it — stripping a prior
    run's marker off every turn is exactly that. So the mapping handed back is
    this one: an ordinary dictionary in every reading, and every change to it
    written straight back to the position it was read from.
    """

    __slots__ = ("_history", "_position")

    def __init__(self, mapping: dict, history: object, position: int) -> None:
        super().__init__(mapping)
        self._history = history
        self._position = position

    def _write_back(self) -> None:
        self._history._write_metadata(self._position, dict(self))

    def __setitem__(self, key: object, value: object) -> None:
        super().__setitem__(key, value)
        self._write_back()

    def __delitem__(self, key: object) -> None:
        super().__delitem__(key)
        self._write_back()

    def __ior__(self, other: object) -> "_LiveMetadata":
        super().__ior__(other)  # type: ignore[misc]
        self._write_back()
        return self

    def pop(self, *args: object) -> object:
        removed = super().pop(*args)  # type: ignore[arg-type]
        self._write_back()
        return removed

    def popitem(self) -> tuple:
        removed = super().popitem()
        self._write_back()
        return removed

    def clear(self) -> None:
        super().clear()
        self._write_back()

    def update(self, *args: object, **kwargs: object) -> None:
        super().update(*args, **kwargs)  # type: ignore[arg-type]
        self._write_back()

    def setdefault(self, key: object, default: object = None) -> object:
        held = super().setdefault(key, default)  # type: ignore[arg-type]
        self._write_back()
        return held


async def _persist_snapshot(engine: QueryEngine) -> None:
    """Write the snapshot through the engine's event stream.

    ``snapshot()`` serialises the FULL conversation, which is a pure-CPU
    section that runs at many turn and tool boundaries. On one event loop
    shared by several runs, that section can starve a neighbour run's pending
    provider socket read and produce a false stall, so it is offloaded to a
    worker thread. The offload blocks this run's own coroutine until the thread
    completes, so no concurrent mutation can race the dump.
    """
    from protocore.contracts.types import Event as DurableEvent

    snapshot = await asyncio.to_thread(engine.snapshot)
    await engine.events.emit(
        DurableEvent(
            run_id=engine.config.run_id,
            name="state_snapshot",
            payload={
                "tenant_id": engine.config.tenant_id,
                "snapshot": snapshot,
            },
        )
    )


async def _drive_one_turn(
    engine: QueryEngine, initial_message: Any | None = None
) -> AsyncIterator[TurnEvent]:
    """Drive one turn end to end, yielding the events a reader may see.

    Records the task driving this run so ``stop()`` can hard-cancel an
    in-flight await instead of only setting the cooperative flag.
    """
    engine._open_turn(initial_message)
    await _persist_snapshot(engine)

    from protocore.runtime.query import _query_raw

    engine._current_turn_task = asyncio.current_task()
    try:
        async for event in _query_raw(engine):
            for projected in engine._project_public_turn_event(event):
                yield projected
    finally:
        engine._current_turn_task = None
        await _persist_snapshot(engine)


__all__ = [
    "REASONING_EFFORTS",
    "RUN_MODES",
    "QueryEngine",
    "QueryEngineConfig",
]
