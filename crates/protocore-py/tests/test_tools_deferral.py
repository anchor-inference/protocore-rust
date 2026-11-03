# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The bound tool deferral against the pin's recorded answers.

``export/gate/golden/tool_deferral.jsonl`` is what the pinned package answered
(``export/gate/golden_cases/tool_deferral.py``); the crate replays it in
``crates/protocore/tests/tools_golden_deferral.rs``. This file asks the same
questions through ``import protocore``: how tools, groups, definitions and the
constants are read from Python objects, and how the decision is handed back.
"""
from __future__ import annotations

import dataclasses
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_roles import ToolRole, ToolRoleMap
from protocore.contracts.types import ToolDefinition
from protocore.runtime import tool_deferral

GOLDEN = Path(__file__).resolve().parents[3] / "export" / "gate" / "golden" / "tool_deferral.jsonl"


class _Group(SimpleNamespace):
    """A group as the deferral reads it: through its JSON dump."""

    def model_dump(self, mode: str = "python") -> dict:
        return dict(vars(self))


class _Tool:
    def __init__(self, spec: dict) -> None:
        self.name = spec["name"]
        self.definition = ToolDefinition.model_validate(spec["definition"])
        if spec["own_group"] is not None:
            self.tool_group = spec["own_group"]
        if spec["discovers"]:
            self.tool_roles = (ToolRole.discovers_tools,)


@pytest.fixture(scope="module")
def cases() -> list[dict]:
    return [json.loads(line) for line in GOLDEN.read_text(encoding="utf-8").split("\n") if line]


def _decision(found: tool_deferral.ToolDeferral) -> dict:
    return {
        "deferred_groups": list(found.deferred_groups),
        "deferred_names": sorted(found.deferred_names),
        "catalogue": found.catalogue,
        "reasons": list(found.reasons),
        "group_loads": [list(pair) for pair in found.group_loads],
        "ruled_groups": list(found.ruled_groups),
    }


def test_every_plan_and_text_is_the_pins(cases: list[dict]) -> None:
    catalogues = {c["name"]: [_Tool(t) for t in c["tools"]] for c in cases if c["kind"] == "catalogue"}
    groups = {c["name"]: [_Group(**g) for g in c["groups"]] for c in cases if c["kind"] == "groups"}
    checked = 0
    for case in cases:
        if case["kind"] == "plan":
            tools = catalogues[case["catalogue"]]
            given = dict(case["args"])
            protected = frozenset(given.pop("protected", ()))
            discovery = tool_deferral.discovery_tool_names(tools, ToolRoleMap())
            assert sorted(discovery) == case["discovery_names"]
            found = tool_deferral.plan_tool_deferral(
                tools=tools, groups=groups[case["groups"]], protected=protected, discovery_names=discovery,
                rc=LoopConstants(**case["rc"]), **given)
            assert _decision(found) == case["decision"], case
            registry = SimpleNamespace(get=lambda name, t=tools: next((x for x in t if x.name == name), None),
                                       tool_groups=lambda g=groups[case["groups"]]: g)
            engine = SimpleNamespace(tools=registry, context_manager=SimpleNamespace(
                discovered_tool_names=lambda n=case["loaded_names"]: list(n)))
            advertised = [t.name for t in tools if t.name not in found.deferred_names] + case["loaded_names"]
            assert tool_deferral.tool_group_states(found, advertised, engine) == case["states"]
        elif case["kind"] == "render":
            declared = {g.name: g for g in groups[case["groups"]]}
            assert tool_deferral.render_tool_catalogue(
                case["deferred"], declared, discovery_tool=case["discovery_tool"],
                max_listed_names=case["max_listed_names"], rules=case["rules"], mark=case["mark"],
            ) == case["answer"]
        elif case["kind"] == "held":
            assert tool_deferral.held_call_text(
                case["name"], case["group"], rules=case["rules"], signature=case["signature"],
                loaded=case["loaded"], first=case["first"], mark=case["mark"], unloaded=case["unloaded"],
                discovery_tool=case["discovery_tool"]) == case["answer"]
        elif case["kind"] == "mark":
            scope = tool_deferral.tool_rules_scope(case["tenant"], case["session"])
            assert scope == case["scope"]
            assert tool_deferral.tool_rules_mark(scope, case["key"]) == case["mark"]
        elif case["kind"] == "overflow":
            definitions = [t.definition for t in catalogues[case["catalogue"]]]
            split = case["split"]
            assert tool_deferral.group_load_overflow(
                LoopConstants(**case["rc"]), definitions[:split], definitions[split:]) == case["answer"]
        else:
            continue
        checked += 1
    assert checked > 900


def test_the_decision_is_the_pins_frozen_dataclass() -> None:
    nothing = tool_deferral.NO_DEFERRAL
    assert dataclasses.is_dataclass(nothing)
    assert [f.name for f in dataclasses.fields(nothing)] == [
        "deferred_groups", "deferred_names", "catalogue", "reasons", "group_loads", "ruled_groups"]
    # The catalog states no default for the tuple and frozenset fields yet, so
    # the instance is built with every field given.
    assert nothing == tool_deferral.ToolDeferral((), frozenset(), "", (), (), ())
    assert nothing.deferred_names == frozenset() and nothing.catalogue == ""
    changed = dataclasses.replace(nothing, catalogue="x")
    assert changed.catalogue == "x" and nothing.catalogue == ""
    with pytest.raises(dataclasses.FrozenInstanceError):
        nothing.catalogue = "y"  # type: ignore[misc]
    assert tool_deferral.GROUP_LOAD_VIAS == ("search", "select", "group", "direct_call", "seed")
    assert tool_deferral.tool_rules_mark("t") == tool_deferral.tool_rules_mark("t", "")
    assert tool_deferral.tool_group_states(None, [], None) == []
