# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The built-in tools' models and tool classes against the pin's.

The pin's answers are computed in a child interpreter with the pinned
checkout first on ``sys.path`` (its package is also called ``protocore``):
for each case the model's verdict on an input (accepted, and the dump; or
refused), and the inlined schema the tool publishes. ``PROTOCORE_PINNED_TREE``
names the checkout (the gate sets it); otherwise the one under
``export/pinned/``.
"""
from __future__ import annotations

import asyncio
import json
import os
import subprocess
import sys
from pathlib import Path

import pydantic
import pytest

from protocore.contracts.tool_roles import ToolRole
from protocore.contracts.tools import Tool, ToolError
from protocore import _rs
from protocore.tools import ask_user, memory, tool_search

CASES: list[tuple[str, dict]] = [
    ("AskUserOption", {"label": "Yes"}),
    ("AskUserOption", {"label": ""}),
    ("AskUserOption", {"label": "x" * 201}),
    ("AskUserOption", {"label": "ж" * 200, "description": "d", "preview": "┌┐"}),
    ("AskUserOption", {"label": "x", "preview": "p" * 8001}),
    ("AskUserOption", {"label": "x", "id": "1"}),
    ("AskUserQuestion", {"question": "Q?", "allow_custom": True}),
    ("AskUserQuestion", {"question": "Q?"}),
    ("AskUserQuestion", {"question": "Q?", "options": []}),
    ("AskUserQuestion", {"question": "Q?", "multiSelect": True, "allow_custom": True}),
    ("AskUserQuestion", {"question": "Q?", "options": [{"label": "A"}, {"label": "A"}]}),
    ("AskUserQuestion", {"question": "Q?", "options": [{"label": f"o{i}"} for i in range(21)]}),
    ("AskUserQuestion", {"question": "Q?", "header": "", "allow_custom": True}),
    ("AskUserQuestion", {"question": "Q?", "header": "h" * 25, "allow_custom": True}),
    ("AskUserQuestion", {"question": "", "allow_custom": True}),
    ("AskUserQuestion", {"question": "q" * 2001, "allow_custom": True}),
    ("AskUserQuestion", {"question": "Q?", "header": "Chip", "options": [{"label": "A", "description": "a"}],
                         "multiSelect": True, "allow_custom": True}),
    ("AskUserInput", {"questions": []}),
    ("AskUserInput", {"questions": [{"question": f"q{i}", "allow_custom": True} for i in range(11)]}),
    ("AskUserInput", {"questions": [{"question": "same", "allow_custom": True}] * 2}),
    ("AskUserInput", {"questions": [{"question": "x", "allow_custom": True}], "render_mode": "text"}),
    ("AskUserInput", {"question": "x", "render_mode": "text"}),
    ("AskUserInput", {"questions": [{"question": "a", "options": [{"label": "L", "preview": "A → B"}]},
                                    {"question": "b", "allow_custom": True}]}),
    ("AskUserInput", {"questions": [{"question": "a", "options": [{"label": ""}]}]}),
    ("AskUserAnswer", {"question": "Q", "selected": ["A"]}),
    ("AskUserAnswer", {"question": "Q", "custom": ""}),
    ("AskUserAnswer", {"question": "Q", "custom": None}),
    ("AskUserOutput", {"answers": []}),
    ("AskUserOutput", {}),
    ("AskUserOutput", {"answers": [{"question": "Q", "selected": []}], "source": "user"}),
    ("AskUserOutput", {"answers": [{"question": "Q", "selected": ["A", "B"], "custom": "c"}]}),
    ("memory.RememberInput", {"text": "t"}),
    ("memory.RememberInput", {"text": ""}),
    ("memory.RememberInput", {"text": "x" * 8001}),
    ("memory.RememberInput", {"text": "ж" * 8000, "kind": "  decision  ", "scope": "user", "scope_key": "u"}),
    ("memory.RememberInput", {"text": "t", "kind": "   "}),
    ("memory.RememberInput", {"text": "t", "kind": "k" * 64}),
    ("memory.RememberInput", {"text": "t", "kind": "k" * 65}),
    ("memory.RememberInput", {"text": "t", "kind": " " + "k" * 64}),
    ("memory.RememberInput", {"text": "t", "tags": []}),
    ("memory.RememberInput", {"text": 5}),
    ("memory.RecallInput", {}),
    ("memory.RecallInput", {"query": "q" * 2001}),
    ("memory.RecallInput", {"kind": ""}),
    ("memory.RecallInput", {"kind": None, "limit": 50}),
    ("memory.RecallInput", {"limit": 0}),
    ("memory.RecallInput", {"limit": 51}),
    ("memory.RecallInput", {"limit": True}),
    ("memory.RecallInput", {"limit": 5.0}),
    ("memory.RecallInput", {"limit": 5.5}),
    ("memory.RecallInput", {"limit": " 7 "}),
    ("memory.RecallInput", {"limit": "x"}),
    ("memory.RecallInput", {"scope": "global", "scope_key": "", "kind": " fact "}),
    ("memory.ForgetInput", {"memory_id": "m"}),
    ("memory.ForgetInput", {"memory_id": ""}),
    ("memory.ForgetInput", {"memory_id": "m" * 129}),
    ("memory.ForgetInput", {}),
    ("tool_search.ToolSearchInput", {"query": "start a service"}),
    ("tool_search.ToolSearchInput", {}),
    ("tool_search.ToolSearchInput", {"query": "   ", "group": " "}),
    ("tool_search.ToolSearchInput", {"select": "A, ,B ,"}),
    ("tool_search.ToolSearchInput", {"select": ""}),
    ("tool_search.ToolSearchInput", {"select": ["A", "B"], "group": "g"}),
    ("tool_search.ToolSearchInput", {"group": "g" * 201}),
    ("tool_search.ToolSearchInput", {"query": "q" * 1001}),
    ("tool_search.ToolSearchInput", {"query": "q", "extra": 1}),
]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


PIN_SIDE = r"""
import json, sys, warnings
warnings.simplefilter("ignore")
sys.path.insert(0, sys.argv[1])
import pydantic
from protocore.tools import ask_user, memory, tool_search
modules = {"memory": memory, "tool_search": tool_search}
cases = json.loads(sys.stdin.read())
verdicts = []
for model, data in cases:
    module, _, name = model.rpartition(".")
    try:
        made = getattr(modules.get(module, ask_user), name).model_validate(data)
    except pydantic.ValidationError:
        verdicts.append(None)
    else:
        verdicts.append({"dump": made.model_dump(), "json": made.model_dump_json(),
                         "unset": made.model_dump(exclude_unset=True)})
schema = ask_user._inline_json_schema(ask_user.AskUserInput.model_json_schema())
tool = ask_user.AskUserTool
schemas = {name: getattr(module, name).model_json_schema() for module, name in
           ((memory, "RememberInput"), (memory, "RecallInput"), (memory, "ForgetInput"),
            (tool_search, "ToolSearchInput"))}
print(json.dumps({"verdicts": verdicts, "schema": schema, "schemas": schemas, "attrs": {
    "name_": tool.name_, "description_": tool.description_, "always_load": tool.always_load,
    "search_hint": tool.search_hint, "tool_roles": [str(r) for r in tool.tool_roles]}}))
"""


@pytest.fixture(scope="module")
def pin() -> dict:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", PIN_SIDE, str(tree)], input=json.dumps(CASES),
                         capture_output=True, text=True, env=env, check=True)
    return json.loads(out.stdout)


def test_the_models_accept_and_refuse_what_the_pins_do(pin: dict) -> None:
    modules = {"memory": _rs.tools.memory, "tool_search": tool_search}
    for (model, data), expected in zip(CASES, pin["verdicts"], strict=True):
        module, _, name = model.rpartition(".")
        cls = getattr(modules.get(module, ask_user), name)
        if expected is None:
            with pytest.raises(pydantic.ValidationError):
                cls.model_validate(data)
            with pytest.raises(pydantic.ValidationError):
                cls(**data)
            continue
        made = cls.model_validate(data)
        assert made.model_dump() == expected["dump"], (model, data)
        assert made.model_dump_json() == expected["json"], (model, data)
        assert made.model_dump(exclude_unset=True) == expected["unset"], (model, data)
        assert cls(**data) == made


def test_nested_fields_read_back_as_models() -> None:
    payload = ask_user.AskUserInput.model_validate(
        {"questions": [{"question": "a", "options": [{"label": "L", "preview": "A → B"}]}]}
    )
    question = payload.questions[0]
    assert isinstance(question, ask_user.AskUserQuestion)
    assert isinstance(question.options[0], ask_user.AskUserOption)
    assert question.options[0].preview == "A → B"
    # The same list on every read, as an attribute of a Pydantic model is.
    assert payload.questions is payload.questions
    assert question.options is question.options
    output = ask_user.AskUserOutput(answers=[ask_user.AskUserAnswer(question="Q", selected=["A"])])
    assert isinstance(output.answers[0], ask_user.AskUserAnswer)
    assert output.answers[0].selected == ["A"]
    with pytest.raises(pydantic.ValidationError):
        payload.questions = []  # type: ignore[misc]


def test_the_published_schema_is_the_pins(pin: dict) -> None:
    schema = ask_user._inline_json_schema(ask_user.AskUserInput.model_json_schema())
    assert schema == pin["schema"]
    assert "$ref" not in json.dumps(schema) and "$defs" not in json.dumps(schema)


def test_the_tool_class(pin: dict) -> None:
    tool = ask_user.AskUserTool()
    assert isinstance(tool, Tool)
    assert issubclass(ask_user.AskUserTool, Tool)
    assert tool.name == ask_user.ASK_USER_TOOL_NAME == "AskUser"
    attrs = pin["attrs"]
    cls = ask_user.AskUserTool
    assert (cls.name_, cls.description_, cls.always_load, cls.search_hint) == (
        attrs["name_"], attrs["description_"], attrs["always_load"], attrs["search_hint"])
    assert ToolRole.asks_user in cls.tool_roles
    assert [str(role) for role in cls.tool_roles] == attrs["tool_roles"]
    assert cls.__module__ == "protocore.tools.ask_user"
    import inspect

    assert inspect.iscoroutinefunction(tool.invoke)


def test_invoke_pauses_with_the_validated_payload() -> None:
    tool = ask_user.AskUserTool()
    arguments = {"questions": [{"question": "Pick", "options": [{"label": "A"}, {"label": "B"}]}]}
    with pytest.raises(ask_user.AskUserPauseRequested) as raised:
        asyncio.run(tool.invoke(None, arguments))
    assert isinstance(raised.value, ToolError)
    assert isinstance(raised.value.payload, ask_user.AskUserInput)
    assert raised.value.payload.questions[0].options[1].label == "B"
    assert str(raised.value) == "ask_user paused: 1 question(s)"
    with pytest.raises(pydantic.ValidationError):
        asyncio.run(tool.invoke(None, {"questions": []}))


def test_a_host_subclass_keeps_the_native_methods() -> None:
    class Hinted(ask_user.AskUserTool):
        search_hint = "extra words"

    tool = Hinted()
    assert tool.name == "AskUser"
    assert Hinted.always_load is True
    assert tool.search_hint == "extra words"


def test_the_memory_and_search_schemas_are_the_pins(pin: dict) -> None:
    for name, expected in pin["schemas"].items():
        cls = getattr(_rs.tools.memory, name, None) or getattr(tool_search, name)
        assert cls.model_json_schema() == expected, name


def test_the_memory_and_search_helpers() -> None:
    assert memory._normalise_kind(None) is None
    assert memory._normalise_kind("  ") == "fact"
    assert memory._normalise_kind(" x ") == "x"
    assert memory._scannable_strings({"a": "s", "b": ["t", 1], "c": ("u",), "d": 3}) == ["s", "t", "u"]
    assert memory._EMPTY_ALLOWLIST_FALLBACK == frozenset({"session"})
    assert memory.MEMORY_TOOL_NAMES == ("Remember", "Recall", "Forget")
    assert tool_search._loaded_header(["A", "B"], frozenset({"B"})) == [
        "Loaded, and callable from your next step: A.",
        "Already in your tool list, nothing to load: B.",
    ]
    assert tool_search._loaded_header([], None) == ["Nothing was loaded."]
    assert tool_search._advertised(["a", 1]) == frozenset({"a"}) and tool_search._advertised("a") is None
    assert tool_search._allowlist([]) is None and tool_search._allowlist(("x",)) == frozenset({"x"})
    assert tool_search._positive(True, 8) == 8 and tool_search._positive(3, 8) == 3
    assert tool_search._non_negative(0, 3) == 0 and tool_search._non_negative(-1, 3) == 3


def test_the_answer_models_are_mutable_and_the_panel_is_frozen() -> None:
    answer = ask_user.AskUserAnswer(question="Q", selected=["A"])
    answer.custom = "typed"
    assert answer.custom == "typed"
    with pytest.raises(TypeError):
        hash(answer)
    output = ask_user.AskUserOutput(answers=[answer])
    output.answers = [ask_user.AskUserAnswer(question="R")]
    assert output.answers[0].question == "R"
    option = ask_user.AskUserOption(label="L")
    with pytest.raises(pydantic.ValidationError):
        option.label = "M"  # type: ignore[misc]
    assert hash(option) == hash(ask_user.AskUserOption(label="L"))


def test_the_subclassed_inputs_wait_for_python_subclasses() -> None:
    """The pin's hosts subclass RememberInput and RecallInput with fields of
    their own, which the model base does not take yet; the facade keeps the
    stand-ins until it does, and the native classes are checked here under the
    extension's names."""
    assert type(memory.RememberInput).__name__ == "_Unbuilt"
    assert type(memory.RecallInput).__name__ == "_Unbuilt"
    assert _rs.tools.memory.RememberInput(text="t", kind="  ").kind == "fact"
    assert _rs.tools.memory.RecallInput(kind="").kind == "fact"
