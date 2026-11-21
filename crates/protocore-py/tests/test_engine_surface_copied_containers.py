# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A builtin list or dict handed to the engine is copied, and says so.

On the pin ``engine.profile_audit = rows`` makes ``rows`` the attribute, so
``rows.append(x)`` afterwards is the engine's. The native engine keeps its
lists as typed state and takes the items; a builtin container cannot be
watched for a later change, so the change would be lost without a word.
The copy is announced with ``CopiedContainerWarning`` at the assignment
instead - when the caller keeps the container. A temporary one
(``engine._steer_queue = [*queue, item]``, ``engine.x = list(...)``, a row
written in place) nobody can change afterwards, so its copy loses nothing
and is taken silently, as is what the engine hands out (its live lists, the
read-only copies of its rows).

The containers a caller keeps are bound to variables of the function below
the test and read after the assignment, so that from 3.14 on the interpreter
borrows the variable's reference for the operand (``LOAD_FAST_BORROW``),
where a reference count alone cannot tell them from a temporary.
"""
from __future__ import annotations

import re
import warnings

import pytest

from protocore._rs import CopiedContainerWarning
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
        config=QueryEngineConfig(
            run_id="r", tenant_id="t", session_id="s", model_name="m", rc=LoopConstants()
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_a_builtin_list_assigned_to_a_state_list_is_announced_as_copied() -> None:
    engine = _engine()
    rows: list = []
    with pytest.warns(CopiedContainerWarning, match=r"engine\.profile_audit"):
        engine.profile_audit = rows
    # What the warning says: the caller's list is not the engine's.
    rows.append({"kept": False})
    assert list(engine.profile_audit) == []
    intents: list = []
    with pytest.warns(CopiedContainerWarning, match=r"engine\.open_intents"):
        engine.open_intents = intents


def test_a_builtin_dict_put_into_profile_audit_is_announced_as_copied() -> None:
    engine = _engine()
    row = {"x": 1}
    with pytest.warns(CopiedContainerWarning, match=r"engine\.profile_audit"):
        engine.profile_audit.append(row)
    row["x"] = 2
    assert list(engine.profile_audit) == [{"x": 1}]


def test_a_builtin_dict_assigned_to_the_request_manifest_is_announced_as_copied() -> None:
    engine = _engine()
    manifest = {"k": 1}
    with pytest.warns(CopiedContainerWarning, match=r"_last_request_manifest"):
        engine._last_request_manifest = manifest
    manifest["k"] = 2
    assert engine._last_request_manifest == {"k": 1}


def test_what_the_engine_handed_out_is_taken_without_a_warning() -> None:
    engine = _engine()
    engine.profile_audit.append({"x": 1})
    with warnings.catch_warnings():
        warnings.simplefilter("error", CopiedContainerWarning)
        # A row read back is the engine's read-only copy; the live list is
        # the engine's own.
        engine.profile_audit.append(engine.profile_audit[0])
        engine.profile_audit = engine.profile_audit
        engine._last_request_manifest = None
    assert len(engine.profile_audit) == 2


def _silently(write) -> None:
    with warnings.catch_warnings():
        warnings.simplefilter("error", CopiedContainerWarning)
        write()


def test_a_temporary_list_or_row_is_taken_without_a_warning() -> None:
    engine = _engine()

    def writes() -> None:
        engine._steer_queue = [*engine._steer_queue, {"text": "look left"}]
        engine.open_intents = list(engine.open_intents)
        setattr(engine, "_steer_queue", [])
        engine.profile_audit = [{"actor": "user"}]
        engine.profile_audit.append({"actor": "a"})
        engine.profile_audit.insert(0, {"actor": "b"})
        engine.profile_audit.extend([{"actor": "c"}])
        engine.profile_audit.extend({"actor": n} for n in "de")
        engine.profile_audit += [{"actor": "f"}]
        engine.profile_audit[0] = {"actor": "g"}
        engine.profile_audit[0:0] = [{"actor": "h"}]
        engine._last_request_manifest = {"k": 1}

    _silently(writes)
    assert [row["actor"] for row in engine.profile_audit] == [
        "h", "g", "user", "a", "c", "d", "e", "f"
    ]
    assert list(engine._steer_queue) == []
    assert engine._last_request_manifest == {"k": 1}


def _kept_list(engine: QueryEngine) -> list:
    rows: list = []
    engine.open_intents = rows
    return rows


def _kept_row_appended(engine: QueryEngine) -> dict:
    row = {"actor": "kept"}
    engine.profile_audit.append(row)
    return row


def _kept_row_in_a_temporary_list(engine: QueryEngine) -> dict:
    row = {"actor": "kept"}
    engine.profile_audit = [row]
    return row


def _kept_rows_extended(engine: QueryEngine) -> list:
    rows = [{"actor": "kept"}]
    engine.profile_audit.extend(rows)
    return rows


def _kept_manifest(engine: QueryEngine) -> dict:
    manifest = {"k": 1}
    engine._last_request_manifest = manifest
    return manifest


def _kept_list_by_setattr(engine: QueryEngine) -> list:
    paths: list = []
    setattr(engine, "active_rule_paths", paths)
    return paths


@pytest.mark.parametrize(
    ("write", "names"),
    [
        (_kept_list, r"engine\.open_intents"),
        (_kept_row_appended, r"engine\.profile_audit"),
        (_kept_row_in_a_temporary_list, r"engine\.profile_audit"),
        (_kept_rows_extended, r"engine\.profile_audit"),
        (_kept_manifest, r"_last_request_manifest"),
        (_kept_list_by_setattr, r"engine\.active_rule_paths"),
    ],
)
def test_a_container_the_caller_keeps_is_announced_once(write, names) -> None:
    engine = _engine()
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        write(engine)
    copied = [w for w in caught if issubclass(w.category, CopiedContainerWarning)]
    assert len(copied) == 1, [str(w.message) for w in copied]
    assert re.search(names, str(copied[0].message))


@pytest.mark.parametrize("name", ["_steer_queue", "_follow_up_queue"])
def test_a_list_kept_after_assigning_it_to_a_queue_is_the_queue(name: str) -> None:
    # As on the pin the list is the queue itself: nothing is copied, so
    # nothing is announced.
    engine = _engine()
    queue: list = []
    _silently(lambda: setattr(engine, name, queue))
    queue.append({"text": "look left"})
    assert getattr(engine, name) is queue
    assert list(getattr(engine, name)) == [{"text": "look left"}]
