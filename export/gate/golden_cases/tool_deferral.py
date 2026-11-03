#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the tool deferral's decisions, read off the pin.

Run with the interpreter of the pinned upstream package, the pinned checkout on
``sys.path``; it writes ``export/gate/golden/tool_deferral.jsonl``, which
``crates/protocore/tests/tools_golden_deferral.rs`` replays on the crate:

    <pinned python> export/gate/golden_cases/tool_deferral.py --out FILE
    python3 export/gate/golden_cases/tool_deferral.py --check   # the gate

The cases are synthetic catalogues: tools of several sizes, in groups declared
by name and by prefix, eager, auto, lazy and dynamic, with and without rules,
under constants that put the surface under and over the token budget and the
count limit. One JSON object per line, by ``kind``:

- ``mark``: ``tool_rules_scope`` and ``tool_rules_mark`` under a key;
- ``catalogue``: a named list of tools (name, own group, whether they state
  ``discovers_tools``, definition); ``groups``: a named list of groups;
- ``plan``: one ``plan_tool_deferral`` call - a catalogue and a group list by
  name, the constants that differ from the defaults, the keyword arguments -
  and every field of the decision, with ``tool_group_states`` for some loaded
  groups;
- ``overflow``: ``group_load_overflow`` of a catalogue's definitions cut in two
  at ``split``;
- ``render``: one direct ``render_tool_catalogue`` call;
- ``held``: one ``held_call_text`` call;
- ``discovery``: ``discovery_tool_names`` under a role map.
"""
from __future__ import annotations

import sys

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/tool_deferral.py", "tool_deferral.jsonl",
                           ["--out", "{out}"], to_file=True))

import argparse
import itertools
import json
from pathlib import Path
from typing import Any

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_registry import ToolGroup
from protocore.contracts.tool_roles import ToolRole, ToolRoleMap
from protocore.contracts.tools import Tool
from protocore.contracts.types import ToolDefinition, ToolParameterSchema
from protocore.runtime import tool_deferral

OUT = Path(__file__).resolve().parents[1] / "golden" / "tool_deferral.jsonl"


class _Tool(Tool):
    def __init__(self, name: str, definition: ToolDefinition, group: str | None, discovers: bool) -> None:
        self._name = name
        self._definition = definition
        if group is not None:
            self.tool_group = group
        if discovers:
            self.tool_roles = (ToolRole.discovers_tools,)

    @property
    def name(self) -> str:
        return self._name

    @property
    def definition(self) -> ToolDefinition:
        return self._definition

    async def invoke(self, context: Any, arguments: dict[str, Any]) -> Any:  # pragma: no cover
        raise NotImplementedError


def _definition(name: str, size: int) -> ToolDefinition:
    words = " ".join(f"word{i}" for i in range(size))
    properties = {f"arg{i}": {"type": "string", "description": f"argument {i} of {name}"} for i in range(size % 4)}
    return ToolDefinition(
        name=name,
        description=f"{name} does its job. {words}",
        parameters=ToolParameterSchema(properties=properties, required=sorted(properties)[:1]),
    )


def _tool_spec(name: str, size: int, group: str | None = None, discovers: bool = False) -> dict:
    return {"name": name, "size": size, "group": group, "discovers": discovers}


GROUPS: dict[str, list[dict]] = {
    "none": [],
    "mixed": [
        {"name": "browser", "description": "Drive a real browser.", "load": "auto",
         "instructions": "Prefer the operator's browser.\n\nAsk before paying."},
        {"name": "files", "description": "Read and write files", "prefix": "File", "load": "auto"},
        {"name": "sched", "description": "", "load": "lazy"},
        {"name": "Mcp_Github", "description": "GitHub server.  ", "dynamic": True, "prefix": "Mcp_Github_"},
        {"name": "Mcp", "description": "Any server", "dynamic": True, "prefix": "Mcp_",
         "instructions": "Servers are slow."},
        {"name": "core", "description": "Core tools.", "load": "eager", "instructions": "Use them first."},
    ],
    "eager_heavy": [
        {"name": "big", "description": "A big eager group.", "load": "eager"},
        {"name": "small", "description": "A small one.", "load": "auto"},
    ],
}

CATALOGUES: dict[str, list[dict]] = {
    "small": [
        _tool_spec("Read", 5, "core"),
        _tool_spec("Write", 8, "core"),
        _tool_spec("FileList", 3),
        _tool_spec("FileStat", 4),
        _tool_spec("BrowserOpen", 12, "browser"),
        _tool_spec("BrowserClick", 9, "browser"),
        _tool_spec("ToolSearch", 6, None, True),
        _tool_spec("Plain", 2),
    ],
    "servers": [
        *[_tool_spec(f"Mcp_Github_{i:02d}", 20 + i) for i in range(12)],
        *[_tool_spec(f"Mcp_Jira_{i}", 15 + 3 * i) for i in range(5)],
        _tool_spec("ScheduleCreate", 10, "sched"),
        _tool_spec("ScheduleList", 6, "sched"),
        _tool_spec("BrowserOpen", 40, "browser"),
        _tool_spec("Read", 5, "core"),
        _tool_spec("Find", 5),
        _tool_spec("ToolSearch", 6, None, True),
    ],
    "no_discovery": [
        *[_tool_spec(f"File{chr(65 + i)}", 10 + i) for i in range(8)],
        *[_tool_spec(f"Mcp_X_{i}", 30) for i in range(6)],
        _tool_spec("BrowserOpen", 50, "browser"),
        _tool_spec("Read", 5, "core"),
    ],
    "eager": [
        *[_tool_spec(f"Big{i}", 200, "big") for i in range(10)],
        *[_tool_spec(f"Small{i}", 50, "small") for i in range(4)],
        _tool_spec("ToolSearch", 6, None, True),
    ],
}

CONSTANTS: dict[str, dict] = {
    "default": {},
    "off": {"tool_deferral_mode": "off"},
    "tight_tokens": {"model_context_window": 16384, "tool_definitions_ratio": 0.05},
    "tiny_tokens": {"model_context_window": 8192, "tool_definitions_ratio": 0.01},
    "count5": {"max_advertised_tools": 5, "pinned_tool_max_count": 1},
    "count12": {"max_advertised_tools": 12, "pinned_tool_max_count": 3},
    "count3_tokens": {"max_advertised_tools": 3, "pinned_tool_max_count": 1, "model_context_window": 8192,
                      "tool_definitions_ratio": 0.01},
    "listed2": {"tool_catalogue_max_listed_names": 2, "model_context_window": 16384,
                "tool_definitions_ratio": 0.05},
}

ARGUMENTS: dict[str, dict] = {
    "plain": {},
    "protected": {"protected": ["BrowserOpen", "Mcp_Github_00", "Big0"]},
    "restored": {"restored": ["sched", "core", "browser", "nope", "sched"]},
    "restored_reasons": {"restored": ["browser"], "restored_reasons": ["restored", "snapshot"]},
    "loads": {"loads": {"browser": "lazy", "Mcp": "eager", "big": "auto", "files": "bogus"}},
    "loaded_ruled_mark": {"loaded": ["BrowserClick", "Mcp_Jira_1", "Unknown"], "ruled": ["core", "Mcp", "nope"],
                          "mark": "a1b2c3d4"},
    "mark_only": {"mark": "deadbeef"},
}


def _build(catalogue: str) -> list[_Tool]:
    return [_Tool(spec["name"], _definition(spec["name"], spec["size"]), spec["group"], spec["discovers"])
            for spec in CATALOGUES[catalogue]]


def _decision(decision: tool_deferral.ToolDeferral) -> dict:
    return {
        "deferred_groups": list(decision.deferred_groups),
        "deferred_names": sorted(decision.deferred_names),
        "catalogue": decision.catalogue,
        "reasons": list(decision.reasons),
        "group_loads": [list(pair) for pair in decision.group_loads],
        "ruled_groups": list(decision.ruled_groups),
    }


class _Manager:
    def __init__(self, names: list[str]) -> None:
        self._names = names

    def discovered_tool_names(self) -> list[str]:
        return list(self._names)


class _Engine:
    def __init__(self, tools: list[_Tool], groups: list[ToolGroup], discovered: list[str]) -> None:
        declared = groups

        class _Registry:
            def tool_groups(self) -> list[ToolGroup]:
                return declared

            def get(self, name: str) -> _Tool | None:
                return next((tool for tool in tools if tool.name == name), None)

        self.tools = _Registry()
        self.context_manager = _Manager(discovered)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args()
    lines: list[dict] = []

    for scope_args, key in itertools.product(
        [("t-1", None), ("t-1", "s-1"), ("tenant", ""), ("", None), ("Ж", "сессия")],
        ["k", "a much longer key " * 8, "ключ"],
    ):
        scope = tool_deferral.tool_rules_scope(*scope_args)
        lines.append({"kind": "mark", "tenant": scope_args[0], "session": scope_args[1], "key": key,
                      "scope": scope, "mark": tool_deferral.tool_rules_mark(scope, key)})

    for catalogue in CATALOGUES:
        lines.append({
            "kind": "catalogue",
            "name": catalogue,
            "tools": [{"name": tool.name, "own_group": getattr(tool, "tool_group", None),
                       "discovers": ToolRole.discovers_tools in getattr(tool, "tool_roles", ()),
                       "definition": tool.definition.model_dump(mode="json")} for tool in _build(catalogue)],
        })
    for group_set, groups in GROUPS.items():
        lines.append({"kind": "groups", "name": group_set,
                      "groups": [ToolGroup(**group).model_dump(mode="json") for group in groups]})

    for catalogue, group_set, constants, arguments in itertools.product(
        CATALOGUES, GROUPS, CONSTANTS, ARGUMENTS
    ):
        tools = _build(catalogue)
        groups = [ToolGroup(**group) for group in GROUPS[group_set]]
        rc = LoopConstants(**CONSTANTS[constants])
        given = dict(ARGUMENTS[arguments])
        protected = frozenset(given.pop("protected", ()))
        discovery = tool_deferral.discovery_tool_names(tools, ToolRoleMap())
        decision = tool_deferral.plan_tool_deferral(
            tools=tools, groups=groups, protected=protected, discovery_names=discovery, rc=rc, **given
        )
        loaded_names = [tool.name for tool in tools if tool.name in decision.deferred_names][:2]
        engine = _Engine(tools, groups, loaded_names)
        advertised = [tool.name for tool in tools if tool.name not in decision.deferred_names] + loaded_names
        lines.append({
            "kind": "plan",
            "catalogue": catalogue,
            "groups": group_set,
            "constants": constants,
            "arguments": arguments,
            "rc": CONSTANTS[constants],
            "args": {**ARGUMENTS[arguments]},
            "discovery_names": sorted(discovery),
            "decision": _decision(decision),
            "loaded_names": loaded_names,
            "states": tool_deferral.tool_group_states(decision, advertised, engine),
        })

    for catalogue, constants in itertools.product(CATALOGUES, CONSTANTS):
        definitions = [tool.definition for tool in _build(catalogue)]
        rc = LoopConstants(**CONSTANTS[constants])
        for split in (0, 1, len(definitions) // 2, len(definitions)):
            lines.append({
                "kind": "overflow",
                "catalogue": catalogue,
                "rc": CONSTANTS[constants],
                "split": split,
                "answer": tool_deferral.group_load_overflow(rc, definitions[:split], definitions[split:]),
            })

    render_groups = {group["name"]: ToolGroup(**group) for group in GROUPS["mixed"]}
    render_cases = [
        ({}, "", 5, {}, ""),
        ({}, "", 5, {"browser": "Rule one.\r\nRule two.\n\n  indented\u2028sep"}, "m1"),
        ({}, "ToolSearch", 5, {"core": "x", "browser": "y"}, ""),
        ({"browser": ["BrowserA", "BrowserB"]}, "ToolSearch", 5, {}, ""),
        ({"browser": ["BrowserA"], "Mcp": ["Mcp_A", "Mcp_B", "Mcp_C"], "unknown": ["U1"]}, "ToolSearch", 2,
         {"browser": "Be careful.", "core": "Core rules."}, "abcd0123"),
        ({"Mcp_Github": [f"Mcp_Github_{i}" for i in range(4)], "files": ["FileA", "FileB", "FileC"]}, "", 3,
         {}, "mark"),
        ({"Mcp_Github": [f"Mcp_Github_{i}" for i in range(4)]}, "TS", 3, {}, ""),
        ({"Mcp_Github": ["Mcp_Github_1", "Other"]}, "TS", 1, {"Mcp": "Rules of Mcp."}, "zz"),
        ({"sched": ["S1"]}, "", 5, {}, "mm"),
        ({"core": ["Read"], "Mcp": ["Mcp_A"]}, "TS", 5, {}, "mark2"),
    ]
    for deferred, discovery_tool, max_listed, rules, mark in render_cases:
        lines.append({
            "kind": "render",
            "deferred": deferred,
            "discovery_tool": discovery_tool,
            "max_listed_names": max_listed,
            "rules": rules,
            "mark": mark,
            "groups": "mixed",
            "answer": tool_deferral.render_tool_catalogue(
                deferred, render_groups, discovery_tool=discovery_tool, max_listed_names=max_listed,
                rules=rules, mark=mark),
        })

    for first, rules, loaded, unloaded, discovery_tool, mark in itertools.product(
        [True, False], ["", "Rule A.\nRule B."], [["Call"], ["Call", "Other1", "Other2"], []],
        [[], ["U1", "U2", "U3"]], ["", "ToolSearch"], ["", "m4rk"],
    ):
        lines.append({
            "kind": "held",
            "name": "Call",
            "group": "grp",
            "rules": rules,
            "signature": "Call(path: string, limit?: integer)",
            "loaded": loaded,
            "first": first,
            "mark": mark,
            "unloaded": unloaded,
            "discovery_tool": discovery_tool,
            "answer": tool_deferral.held_call_text(
                "Call", "grp", rules=rules, signature="Call(path: string, limit?: integer)", loaded=loaded,
                first=first, mark=mark, unloaded=unloaded, discovery_tool=discovery_tool),
        })

    for declared in ([], ["Read"], ["Read", "Nope"]):
        tools = _build("small")
        roles = ToolRoleMap().with_tool(declared[0], ToolRole.discovers_tools) if declared else ToolRoleMap()
        for name in declared[1:]:
            roles = roles.with_tool(name, ToolRole.discovers_tools)
        lines.append({
            "kind": "discovery",
            "declared": declared,
            "tools": [{"name": tool.name, "discovers": ToolRole.discovers_tools in getattr(tool, "tool_roles", ())}
                      for tool in tools],
            "answer": sorted(tool_deferral.discovery_tool_names(tools, roles)),
        })

    with args.out.open("w", encoding="utf-8") as out:
        for line in lines:
            out.write(json.dumps(line, ensure_ascii=False, sort_keys=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
