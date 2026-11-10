# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The plan helpers of ``loop_strategies`` on the wheel, against the pin's own.

The pin's module imports the whole runtime, so its pure helpers are cut out
of the source (by name, with ``ast``) and run in a namespace seeded from the
facade's models and parsers; the wheel's module is asked the same questions.
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it).
"""
from __future__ import annotations

import ast
import os
from pathlib import Path

import pytest

import protocore.runtime.loop_strategies as native
from protocore.contracts.types import ToolDefinition, ToolParameterSchema
from protocore.json_utils import (
    OutputParserException,
    parse_complete_json,
    strip_thinking,
    structured_json_candidates,
)

_NAMES = {
    "PLAN_TOOL_NAME",
    "PLAN_SUMMARY_MAX_LENGTH",
    "_DEEP_PLAN_REASONING_ATTR",
    "_PLAN_FALLBACK_RESPONSE_FORMATS",
    "plan_tool_schema",
    "_plan_tool_definition",
    "_plan_fallback_instruction",
    "_parse_plan_text",
}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


@pytest.fixture(scope="module")
def pin() -> dict:
    source = (_pinned_tree() / "protocore" / "runtime" / "loop_strategies.py").read_text()
    keep = []
    for node in ast.parse(source).body:
        target = None
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            target = node.name
        elif isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
            target = node.targets[0].id
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            target = node.target.id
        if target in _NAMES:
            keep.append(node)
    namespace = {
        "Any": object,
        "ToolDefinition": ToolDefinition,
        "ToolParameterSchema": ToolParameterSchema,
        "OutputParserException": OutputParserException,
        "parse_complete_json": parse_complete_json,
        "strip_thinking": strip_thinking,
        "structured_json_candidates": structured_json_candidates,
    }
    exec(compile(ast.Module(body=keep, type_ignores=[]), "<pin loop_strategies>", "exec"), namespace)
    return namespace


def test_the_constants_are_the_pins(pin) -> None:
    for name in ("PLAN_TOOL_NAME", "PLAN_SUMMARY_MAX_LENGTH", "_DEEP_PLAN_REASONING_ATTR",
                 "_PLAN_FALLBACK_RESPONSE_FORMATS"):
        assert getattr(native, name) == pin[name], name


@pytest.mark.parametrize("surface", [[], ["Read"], ["Read", "Write", "Bash"]])
@pytest.mark.parametrize("summary", [False, True])
def test_the_schema_the_definition_and_the_instruction_are_the_pins(pin, surface, summary) -> None:
    assert native.plan_tool_schema(surface, summary) == pin["plan_tool_schema"](surface, summary)
    assert native._plan_tool_definition(surface, summary) == pin["_plan_tool_definition"](surface, summary)
    assert native._plan_fallback_instruction(surface, summary) == pin["_plan_fallback_instruction"](
        surface, summary
    )


_TEXTS = [
    "",
    "   \n",
    "no json here",
    '{"plan": ["a"], "next_tool": "Read", "task_complete": false}',
    'prose before ```json\n{"plan": ["a", "b"], "next_tool": "Write", "task_complete": true}\n``` after',
    '<think>{"plan": ["ignored"]}</think>{"plan": ["x"], "next_tool": "Read", "task_complete": false}',
    '[1, 2, 3]',
    '{"plan": [',
    '{"a": {"b": 1}} {"c": 2}',
]


@pytest.mark.parametrize("text", _TEXTS)
def test_the_plan_text_is_read_as_the_pin_reads_it(pin, text) -> None:
    assert native._parse_plan_text(text) == pin["_parse_plan_text"](text)
