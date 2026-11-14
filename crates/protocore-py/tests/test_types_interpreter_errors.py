# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Errors the interpreter words, as the running interpreter words them.

Where the pin fails with an error of CPython itself, the text is the running
interpreter's, and it changes between versions: 3.13 rewrote the ``super()``
error, added "Did you mean" to a keyword a function does not have and "and no
__dict__ for setting new attributes" to an assignment a slotted class has no
place for; 3.14 rewrote the error of ``await`` on what is not awaitable, of a
float division by zero, and of an unhashable set element or dict key. Each
question is asked of the pin's classes in a child interpreter and of the
wheel's in another, both on the interpreter running this test, and the
answers (the exception's class and text) must be the same.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    r'''
    import asyncio, dataclasses, json, sys, warnings
    warnings.simplefilter("ignore")
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])

    from protocore.contracts.middleware import LifecycleDisposer
    from protocore.contracts.tool_registry import make_tool_group
    from protocore.contracts.tool_roles import ToolRoleMap
    from protocore.contracts.background import TaskRecord
    from protocore.contracts.llm import CacheBreakpoint
    from protocore.events import EventBus
    from protocore.runtime.chain_parser import CommandSegment
    from protocore.runtime.context.budgets import TokenBudgets
    from protocore.runtime.context.carrier import Carrier
    from protocore.runtime.context.compaction import CompactionState
    from protocore.runtime.context.ledger import Ledger, OperatorQuote
    from protocore.runtime.context.session_compaction import SummaryPrompts, compact_session
    from protocore.runtime.deadline_clock import restore_deadline_clock
    from protocore.runtime.loop_state import LoopState, assert_transition, is_terminal
    from protocore.runtime.tool_dispatch import ToolDispatcher
    from protocore.runtime.tool_registry import ToolRegistry
    from protocore.runtime.usage import TokenUsage
    from protocore.tests_support.runtime import InMemoryRuntime, build_in_memory_runtime
    from protocore.tools.memory import RememberInput, RememberTool
    from protocore.tools.tool_search import ToolSearchTool

    out = {}

    def ask(label, call):
        try:
            value = call()
        except BaseException as error:
            out[label] = [type(error).__name__, str(error)]
        else:
            out[label] = ["returned", type(value).__name__]

    def budgets(**changed):
        values = dict(
            max_context=1, compaction_trigger_tokens=1, configured_trigger_tokens=1,
            trigger_limited_by="ratio", compaction_emergency_tokens=1,
            tool_result_truncation_threshold=1, system_prompt_max_tokens=1,
            skill_index_budget_tokens=1, loaded_skills_budget_tokens=1,
            tool_definitions_budget_tokens=1, user_context_budget_tokens=1,
            history_budget_tokens=1)
        values.update(changed)
        return TokenBudgets(**values)

    # A keyword the signature does not have, one letter off a name it does.
    ask("kw.token_budgets", lambda: budgets(max_contex=1))
    ask("kw.token_budgets.far", lambda: budgets(zzzzzzzz=1))
    ask("kw.make_tool_group", lambda: make_tool_group("g", "d", prefx="p"))
    ask("kw.lifecycle_disposer", lambda: LifecycleDisposer(lambda: None, ownr="o", point="p"))
    ask("kw.lifecycle_disposer.self", lambda: LifecycleDisposer(lambda: None, sel="o"))
    ask("kw.tool_dispatcher", lambda: ToolDispatcher(registr=None, permission_gate=None))
    ask("kw.tool_usage_add", lambda: TokenUsage().add(input_token=1))
    ask("kw.restore_deadline_clock", lambda: restore_deadline_clock(now_wal=1.0, now_monotonic=1.0))
    ask("kw.tool_search_tool", lambda: ToolSearchTool(registri=ToolRegistry()))
    ask("kw.tool_registry", lambda: ToolRegistry(lexicn=None))
    ask("kw.remember_tool", lambda: RememberTool(object(), scaner=None))
    ask("kw.compact_session", lambda: compact_session([], summariser=[]))
    ask("kw.summary_prompts", lambda: SummaryPrompts(rule="x"))
    ask("kw.cache_breakpoint", lambda: CacheBreakpoint(1, "x", "r", tt="1h"))
    ask("kw.in_memory_runtime", lambda: InMemoryRuntime(tenant_i="t"))
    ask("kw.model_dump", lambda: RememberInput(text="f").model_dump(mod="json"))
    ask("kw.model_dump_json", lambda: RememberInput(text="f").model_dump_json(indnt=2))

    # A name a frozen slots=True dataclass has no field for: its super() call.
    ask("super.operator_quote", lambda: setattr(OperatorQuote("t"), "unknown", 1))
    ask("super.carrier.del", lambda: delattr(
        Carrier(text="t", tokens=1, sections=(), headed=True, clamped=False), "unknown"))
    ask("super.command_segment", lambda: setattr(CommandSegment("ls"), "unknown", 1))
    ask("super.tool_role_map", lambda: setattr(ToolRoleMap(), "unknown", 1))

    # A frozen dataclass without slots refuses every name as frozen.
    ask("frozen.summary_prompts", lambda: setattr(SummaryPrompts(), "unknown", 1))
    ask("frozen.summary_prompts.del", lambda: delattr(SummaryPrompts(), "unknown"))

    # A name a slotted class has no slot for.
    ask("slots.compaction_state", lambda: setattr(CompactionState(), "unknown", 1))
    ask("slots.ledger", lambda: setattr(Ledger(), "unknown", 1))
    ask("slots.in_memory_runtime", lambda: setattr(build_in_memory_runtime(), "unknown", 1))
    ask("slots.task_record", lambda: setattr(TaskRecord("t", "s"), "unknown", 1))

    # Unhashable values where the pin looks them up in a set or a dict.
    ask("hash.is_terminal", lambda: is_terminal([]))
    ask("hash.assert_transition.from", lambda: assert_transition([], LoopState.RUNNING))
    ask("hash.assert_transition.to", lambda: assert_transition(LoopState.PENDING, []))
    ask("hash.assert_transition.set_to", lambda: assert_transition(LoopState.PENDING, {"x"}))
    ask("hash.event_bus.subscribe", lambda: EventBus().subscribe([], lambda payload: None))
    ask("hash.event_bus.count", lambda: EventBus().subscriber_count([]))
    ask("hash.tool_role_map.set", lambda: {ToolRoleMap()})
    ask("hash.tool_role_map.dict", lambda: {ToolRoleMap(): 1})
    ask("hash.tool_role_map", lambda: hash(ToolRoleMap()))

    print(json.dumps(out, sort_keys=True))
    '''
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _ask(tree: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", SCRIPT, tree], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout.strip().splitlines()[-1])


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask(str(_pinned_tree())), _ask("-")


def test_every_question_fails_on_the_pin(answers) -> None:
    pin, wheel = answers
    assert sorted(pin) == sorted(wheel)
    assert [label for label, answer in pin.items() if answer[0] == "returned"] == []


def test_every_error_reads_as_the_running_interpreter_writes_it(answers) -> None:
    pin, wheel = answers
    wrong = {label: {"pin": pin[label], "wheel": wheel[label]} for label in pin if pin[label] != wheel[label]}
    assert not wrong, json.dumps(wrong, indent=1)


def test_a_near_miss_keyword_is_suggested_from_3_13_on(answers) -> None:
    _, wheel = answers
    suggested = "Did you mean 'max_context'?" in wheel["kw.token_budgets"][1]
    assert suggested == (sys.version_info >= (3, 13))
    assert "Did you mean" not in wheel["kw.token_budgets.far"][1]
