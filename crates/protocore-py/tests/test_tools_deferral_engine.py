# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The deferral functions that take the engine, and the engine attributes they keep.

The pin's own tests (``tests/unit/runtime/test_tool_deferral.py`` and the
scenarios) ask the behaviour; this file asks the surface the facade adds: the
private attributes of the engine, what an object that is not the engine is
refused with, and that a function writes where the next turn reads.
"""
from __future__ import annotations

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_roles import ToolRole
from protocore.contracts.tools import Tool, ToolContext
from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult
from protocore.runtime import tool_deferral
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


class _Tool(Tool):
    def __init__(self, name: str, *, roles: tuple = ()) -> None:
        self._name = name
        if roles:
            self.tool_roles = roles

    @property
    def name(self) -> str:
        return self._name

    @property
    def definition(self) -> ToolDefinition:
        return ToolDefinition(
            name=self._name,
            description=f"{self._name} tool",
            parameters=ToolParameterSchema(type="object", properties={}, required=[]),
        )

    async def invoke(self, context: ToolContext, arguments: dict) -> ToolResult:
        return ToolResult(tool_call_id="c", content="")


def _engine(*tools: _Tool, **config) -> QueryEngine:
    registry = InMemoryToolRegistry()
    for tool in tools:
        registry.register(tool)
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096),
            **config,
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def test_the_attributes_the_module_keeps_are_the_pins_at_construction() -> None:
    engine = _engine()
    assert engine._tool_deferral is None
    assert engine._tool_deferral_key is None
    assert engine._restored_deferred_groups is None
    assert engine._tool_group_rules_given == set()
    assert engine._catalogue_takes_loaded_rules is False
    assert isinstance(engine._tool_rules_mark, str) and len(engine._tool_rules_mark) == 8
    assert engine._seeded_tool_names == ()
    assert engine._pending_seed_tool_groups == ()
    assert engine._advertised_tool_names is None
    assert engine._discovered_when_advertised == frozenset()


def test_an_attribute_assigned_is_read_back_and_seen_by_the_functions() -> None:
    engine = _engine()
    engine._advertised_tool_names = frozenset({"A"})
    assert engine._advertised_tool_names == frozenset({"A"})
    engine._tool_group_rules_given = {"g"}
    assert engine._tool_group_rules_given == {"g"}
    engine._pending_seed_tool_groups = ("srv",)
    assert engine._pending_seed_tool_groups == ("srv",)
    # Nothing registered: the seed finds no tool, and takes the request.
    tool_deferral.seed_tool_groups(engine)
    assert engine._pending_seed_tool_groups == ()


def test_the_prefix_restart_reopens_the_decision() -> None:
    engine = _engine(_Tool("A"))
    decision = tool_deferral.ensure_tool_deferral(engine)
    assert engine._tool_deferral == decision
    assert tool_deferral.ensure_tool_deferral(engine) == decision
    tool_deferral.note_prompt_prefix_restarted(engine)
    assert engine._catalogue_takes_loaded_rules is True
    assert engine._tool_deferral_key is None


def test_the_surface_is_the_registrys_own_order() -> None:
    engine = _engine(_Tool("Zeta"), _Tool("Alpha"))
    # The order is the registry's own; the in-memory one keeps insertion order.
    assert [d.name for d in tool_deferral.build_tool_surface(engine)] == ["Zeta", "Alpha"]
    assert tool_deferral.tool_catalogue_block(engine) == ""


def test_the_admits_callable_follows_the_engines_policy() -> None:
    engine = _engine(_Tool("A"))
    assert tool_deferral._admits(engine)("A") is True


@pytest.mark.parametrize("name", ["build_tool_surface", "tool_catalogue_block"])
def test_an_object_that_is_not_the_engine_is_refused(name: str) -> None:
    with pytest.raises(TypeError, match="object"):
        getattr(tool_deferral, name)(object())


def test_the_roles_a_tool_names_for_itself_are_read_as_the_pin_reads_them() -> None:
    engine = _engine(_Tool("A"), _Tool("Find", roles=(ToolRole.discovers_tools,)))
    # Every admitted tool fits: the discovery tool has nothing to find.
    assert [d.name for d in tool_deferral.build_tool_surface(engine)] == ["A"]
