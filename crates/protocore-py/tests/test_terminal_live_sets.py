# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The engine's set attributes of the terminal area answer as the pin's ``set``s.

On the pin each is a ``set`` the turn changes in place. Here each reads as a
live set over the crate's state: ``isinstance(x, set)`` holds, the set
operations and methods answer as a ``set``'s (a new plain ``set`` for ``|``
and the like, the state written for ``|=`` and the ``*_update`` methods), and
a copy is a plain ``set``. The same test passes on the pin.
"""
from __future__ import annotations

import copy
import pickle

import pytest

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


def _engine() -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


NAMES = ["_pending_reads_satisfied", "_pending_reads_abandoned", "_longfile_truncated_paths",
         "_mid_chunked_write_paths", "_circuit_broken_tools", "_circuit_breaker_notified_tools"]


@pytest.mark.parametrize("name", NAMES)
def test_a_set_attribute_is_a_set(name: str) -> None:
    engine = _engine()
    live = getattr(engine, name)
    assert isinstance(live, set)
    live.add("a")
    live |= {"b", "c"}
    assert getattr(engine, name) == {"a", "b", "c"}
    assert live | {"d"} == {"a", "b", "c", "d"} and type(live | {"d"}) is set
    assert {"d"} | live == {"a", "b", "c", "d"}
    assert live & {"a", "z"} == {"a"} and {"a", "z"} & live == {"a"}
    assert live - {"a"} == {"b", "c"} and {"a", "z"} - live == {"z"}
    assert live ^ {"a", "z"} == {"b", "c", "z"}
    assert live <= {"a", "b", "c", "d"} and live >= {"a"} and live < {"a", "b", "c", "x"} and not live > live
    assert live.issubset({"a", "b", "c"}) and live.issuperset({"b"}) and live.isdisjoint({"q"})
    assert live.union({"q"}, ["r"]) == {"a", "b", "c", "q", "r"}
    live -= {"c"}
    assert getattr(engine, name) == {"a", "b"}
    live.difference_update({"a"})
    assert getattr(engine, name) == {"b"}
    live.symmetric_difference_update({"b", "e"})
    assert getattr(engine, name) == {"e"}
    live.intersection_update({"e", "f"})
    assert getattr(engine, name) == {"e"}
    assert type(copy.copy(live)) is set and copy.copy(live) == {"e"}
    assert pickle.loads(pickle.dumps(live)) == {"e"}
    assert live.pop() == "e" and getattr(engine, name) == set()
    with pytest.raises(KeyError):
        live.pop()
    with pytest.raises(TypeError):
        live | ["x"]
    with pytest.raises(TypeError):
        hash(live)


@pytest.mark.parametrize("name", NAMES)
def test_type_of_a_live_set_is_the_extension_s_class(name: str) -> None:
    """Accepted deviation 12 (``docs/native.md``): ``type(x)`` is the
    extension's class; the host's recipe - ``isinstance`` and ``set(x)`` -
    answers as on the pin."""
    import collections.abc

    engine = _engine()
    live = getattr(engine, name)
    live.add("a")
    assert isinstance(live, set) and isinstance(live, collections.abc.Set)
    assert live.__class__ is set
    exact = set(live)
    assert type(exact) is set and exact == {"a"}
    if type(live) is not set:
        assert type(live).__module__ == "protocore._rs" and type(live).__name__ == "_EngineStateSet"
