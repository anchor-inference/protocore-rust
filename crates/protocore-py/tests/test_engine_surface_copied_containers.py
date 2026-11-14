# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A builtin list or dict handed to the engine is copied, and says so.

On the pin ``engine.profile_audit = rows`` makes ``rows`` the attribute, so
``rows.append(x)`` afterwards is the engine's. The native engine keeps its
lists as typed state and takes the items; a builtin container cannot be
watched for a later change, so the change would be lost without a word.
The copy is announced with ``CopiedContainerWarning`` at the assignment
instead. What the engine hands out (its live lists, the read-only copies of
its rows) is the engine's own and is taken without a warning.
"""
from __future__ import annotations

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
    with pytest.warns(CopiedContainerWarning, match=r"engine\.open_intents"):
        engine.open_intents = []


def test_a_builtin_dict_put_into_profile_audit_is_announced_as_copied() -> None:
    engine = _engine()
    row = {"x": 1}
    with pytest.warns(CopiedContainerWarning, match=r"engine\.profile_audit"):
        engine.profile_audit.append(row)
    row["x"] = 2
    assert list(engine.profile_audit) == [{"x": 1}]


def test_a_builtin_dict_assigned_to_the_request_manifest_is_announced_as_copied() -> None:
    engine = _engine()
    with pytest.warns(CopiedContainerWarning, match=r"_last_request_manifest"):
        engine._last_request_manifest = {"k": 1}


def test_what_the_engine_handed_out_is_taken_without_a_warning() -> None:
    engine = _engine()
    with pytest.warns(CopiedContainerWarning):
        engine.profile_audit.append({"x": 1})
    with warnings.catch_warnings():
        warnings.simplefilter("error", CopiedContainerWarning)
        # A row read back is the engine's read-only copy; the live list is
        # the engine's own.
        engine.profile_audit.append(engine.profile_audit[0])
        engine.profile_audit = engine.profile_audit
        engine._last_request_manifest = None
    assert len(engine.profile_audit) == 2
