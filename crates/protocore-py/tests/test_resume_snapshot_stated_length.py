# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A set or a mapping in a snapshot is read no further than the length it states.

The input budget of a resume is counted from a container's length before its
items are read (deviation 13 of ``docs/native.md``). A ``set`` subclass with
its own ``__iter__``, or a ``Mapping`` whose ``__len__`` says less than its
keys give, could still be iterated without end past that count; a ``Sequence``
is read by index up to its length already. Each is read up to the length it
states, as the budget counted it.
"""
from __future__ import annotations

import asyncio
import collections.abc
import sys
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import test_resume_counter_range_probe as probe  # noqa: E402

sys.path.remove(str(Path(__file__).parent))

#: How far a container may be iterated before the test calls it unbounded.
_PAST = 10_000


class _EndlessKeys(collections.abc.Mapping):  # type: ignore[type-arg]
    """States one key, gives keys without end."""

    def __init__(self) -> None:
        self.read = 0

    def __len__(self) -> int:
        return 1

    def __iter__(self) -> Any:
        while True:
            self.read += 1
            if self.read > _PAST:
                raise RuntimeError("iterated past the length the mapping states")
            yield f"k{self.read}"

    def __getitem__(self, key: Any) -> Any:
        return 5


class _EndlessSet(set):  # type: ignore[type-arg]
    """Holds two items, iterates without end."""

    def __iter__(self) -> Any:
        read = 0
        while True:
            read += 1
            if read > _PAST:
                raise RuntimeError("iterated past the length the set holds")
            yield read


@pytest.mark.parametrize(
    ("value", "expected"),
    [(_EndlessKeys, {"k1": 5}), (lambda: _EndlessSet({1, 2}), [1, 2])],
    ids=["mapping", "set-subclass"],
)
def test_a_container_is_read_no_further_than_its_length(value: Any, expected: Any) -> None:
    snapshot = probe._base()
    snapshot["terminal_candidate"] = {"wide": value()}
    engine = probe._engine()
    asyncio.run(engine.resume_from_snapshot(snapshot))
    assert engine.snapshot()["terminal_candidate"] == {"wide": expected}
