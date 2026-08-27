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
from collections.abc import AsyncIterator, Callable
from typing import TYPE_CHECKING, Any, ClassVar

from dataclasses import FrozenInstanceError

from protocore._native.runtime.query_engine import (
    REASONING_EFFORTS,
    RUN_MODES,
    QueryEngine,
)
from protocore._native.runtime.query_engine import (
    QueryEngineConfig as _NativeQueryEngineConfig,
)
from protocore.contracts.observability import CacheObserverProtocol
from protocore.contracts.runtime_constants import RuntimeConstants
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.contracts.types import ToolCall, ToolPrecondition
from protocore.contracts.verification import VerificationDelivery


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

    # The fields are the base's, and a caller asking what this class states
    # gets the same answer either way — so the declaration is taken from where
    # it already is rather than written out a second time here, where the two
    # copies could drift apart. A class states its shape in its own
    # ``__annotations__``: the interpreter builds one out of a class body and
    # does not look past it to a base, so a subclass that states nothing is
    # read as stating nothing.
    __annotations__ = dict(_NativeQueryEngineConfig.__annotations__)

    def __setattr__(self, name: str, value: object) -> None:
        raise FrozenInstanceError(f"cannot assign to field {name!r}")

    def __delattr__(self, name: str) -> None:
        raise FrozenInstanceError(f"cannot delete field {name!r}")

from protocore.runtime.events import EventType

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


async def _drive_one_turn(
    engine: QueryEngine, initial_message: Any | None = None
) -> AsyncIterator[TurnEvent]:
    """Drive one turn end to end, yielding the events a reader may see.

    Everything inside is native — opening the turn, driving it, projecting each
    event through the delivery boundary, writing the snapshot. What is stated
    here is the shape around them, and the shape is the reason.

    The final snapshot is written in a ``finally``, and a caller that stops
    iterating part way through a turn must still get it: that snapshot is what
    a resume reads. A real asynchronous generator is finalised by the
    interpreter — abandoning one schedules its close, the close throws in at the
    suspended yield, and the ``finally`` runs. An object that merely implements
    the asynchronous-iterator protocol gets none of that: nothing finalises it,
    and its close has no yield to throw into. Stating this shape as a generator
    is what keeps the guarantee.

    It also records the task driving this run, so a stop can hard-cancel an
    in-flight await rather than only setting the cooperative flag.
    """
    engine._open_turn(initial_message)
    await engine._persist_snapshot()

    from protocore.runtime.query import _query_raw

    engine._current_turn_task = asyncio.current_task()
    try:
        async for event in _query_raw(engine):
            for projected in engine._project_public_turn_event(event):
                yield projected
    finally:
        engine._current_turn_task = None
        await engine._persist_snapshot()


# What a reader turn emits from inside a tool round rather than around it. The
# engine projects a turn's public events natively; this states the same set as
# a value, for a caller that filters a stream of its own the same way.
_READER_TURN_INTERIOR_EVENT_TYPES = frozenset(
    {
        EventType.TOOL_SURFACE_ADVERTISED,
        EventType.TOOL_USE_START,
        EventType.TOOL_USE_INPUT_DELTA,
        EventType.TOOL_USE_STOP,
        EventType.TOOL_RESULT,
        EventType.TOOL_CALL_PENDING,
    }
)

__all__ = [
    "REASONING_EFFORTS",
    "RUN_MODES",
    "_READER_TURN_INTERIOR_EVENT_TYPES",
    "QueryEngine",
    "QueryEngineConfig",
]
