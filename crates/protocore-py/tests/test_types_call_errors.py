# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A native callable that reads its own arguments refuses a bad call as the pin's signature does.

The pin's functions are Python: a call its signature does not bind fails
with the interpreter's ``TypeError`` before the body runs, its checks in the
interpreter's order (an unknown keyword before a positional count, every
missing name listed, ``self`` counted, the keyword-only ones given named,
"Did you mean" from 3.13 on). Each native callable here takes ``*args,
**kwargs`` and binds them by the pin's signature first. The expected error
is what a Python function of that signature raises on the running
interpreter, so the test holds on every version.
"""
from __future__ import annotations

import pytest

from protocore.contracts.middleware import LifecycleDisposer
from protocore.runtime.context.budgets import TokenBudgets
from protocore.runtime.context.session_compaction import compact_session
from protocore.runtime.deadline_clock import restore_deadline_clock
from protocore.runtime.history_persist import HistoryPersister
from protocore.runtime.tool_dispatch import ToolDispatcher
from protocore.runtime.tool_outcomes import InMemoryToolOutcomeStore
from protocore.runtime.usage import TokenUsage
from protocore.tools.memory import ForgetTool, RememberTool
from protocore.tools.tool_search import ToolSearchTool

_BUDGETS = (
    "max_context, compaction_trigger_tokens, configured_trigger_tokens, trigger_limited_by, "
    "compaction_emergency_tokens, tool_result_truncation_threshold, system_prompt_max_tokens, "
    "skill_index_budget_tokens, loaded_skills_budget_tokens, tool_definitions_budget_tokens, "
    "user_context_budget_tokens, history_budget_tokens"
)


def _reference(qualname: str, signature: str):
    namespace: dict = {}
    exec(f"def f({signature}): pass", namespace)  # noqa: S102 - a signature of the test's own
    function = namespace["f"]
    function.__name__ = qualname.rpartition(".")[2]
    function.__qualname__ = qualname
    return function


def _raised(call) -> tuple[type, str]:
    with pytest.raises(BaseException) as caught:
        call()
    return type(caught.value), str(caught.value)


_DISPATCHER = (
    "self, *, registry, permission_gate, hook_manager=None, tool_error_counter=None, roles=None, "
    "resilience_classifier=None, blob_store=None"
)
_DEADLINE = "*, persisted_epoch=None, persisted_elapsed=None, now_wall, now_monotonic"
_ADD = (
    "self, *, input_tokens=None, output_tokens=None, cache_read_tokens=None, "
    "cache_creation_tokens=None"
)

# (native call, qualname, the pin's signature, args, kwargs); a method's
# reference is called with a stand-in for ``self``.
_CASES = [
    (lambda *a, **k: TokenUsage().add(*a, **k), "TokenUsage.add", _ADD, (None,), {"othr": 1}),
    (lambda *a, **k: TokenUsage().add(*a, **k), "TokenUsage.add", _ADD, (1,), {}),
    (restore_deadline_clock, "restore_deadline_clock", _DEADLINE, (), {}),
    (restore_deadline_clock, "restore_deadline_clock", _DEADLINE, (1,), {"now_wall": 1.0}),
    (restore_deadline_clock, "restore_deadline_clock", _DEADLINE, (), {"now_wall": "x"}),
    (ToolDispatcher, "ToolDispatcher.__init__", _DISPATCHER, (None,), {"registry": None}),
    (ToolDispatcher, "ToolDispatcher.__init__", _DISPATCHER, (), {"registr": None}),
    (ToolDispatcher, "ToolDispatcher.__init__", _DISPATCHER, (), {}),
    (TokenBudgets, "TokenBudgets.__init__", f"self, {_BUDGETS}", (), {"max_contex": 1}),
    (TokenBudgets, "TokenBudgets.__init__", f"self, {_BUDGETS}", (1,), {"max_context": 2}),
    (TokenBudgets, "TokenBudgets.__init__", f"self, {_BUDGETS}", (None,) * 13, {"zz": 1}),
    (InMemoryToolOutcomeStore, "InMemoryToolOutcomeStore.__init__", "self", (1,), {}),
    (InMemoryToolOutcomeStore, "InMemoryToolOutcomeStore.__init__", "self", (), {"zz": 1}),
    (LifecycleDisposer, "LifecycleDisposer.__init__", "self, remove, *, owner, point", (None, None), {"owner": "o"}),
    (ToolSearchTool, "ToolSearchTool.__init__", "self, registry", (), {}),
    (ToolSearchTool, "ToolSearchTool.__init__", "self, registry", (None, None), {"zz": 1}),
    (ForgetTool, "ForgetTool.__init__", "self, store", (None, None), {}),
    (
        RememberTool,
        "RememberTool.__init__",
        "self, store, *, scanner=None, record_provenance=None, provenance_source=None, "
        "input_model=None, write_policy=None",
        (None, None),
        {"scanner": None},
    ),
    (
        compact_session,
        "compact_session",
        "history, *, summarisers, keep_recent_messages=None",
        (),
        {"keep_recent_messages": 0},
    ),
    (compact_session, "compact_session", "history, *, summarisers", ([],), {}),
]


@pytest.mark.parametrize(("native", "qualname", "signature", "args", "kwargs"), _CASES)
def test_a_bad_call_fails_with_the_interpreters_error_of_the_pins_signature(
    native, qualname, signature, args, kwargs
) -> None:
    reference = _reference(qualname, signature)
    given = ((None, *args) if signature.startswith("self") else args)
    assert _raised(lambda: native(*args, **kwargs)) == _raised(lambda: reference(*given, **kwargs))


def test_a_class_with_no_init_of_its_own_takes_no_arguments() -> None:
    reference = type("HistoryPersister", (), {})
    assert _raised(lambda: HistoryPersister(1)) == _raised(lambda: reference(1))
    assert _raised(lambda: HistoryPersister(zz=1)) == _raised(lambda: reference(zz=1))


def test_a_subclass_whose_init_takes_arguments_is_still_made() -> None:
    class Store(InMemoryToolOutcomeStore):
        def __init__(self, label):
            super().__init__()
            self.label = label

    class Persister(HistoryPersister):
        def __init__(self, target, *, mode="full"):
            self.target = target
            self.mode = mode

    assert Store("s").label == "s"
    assert Persister("t", mode="delta").mode == "delta"


def test_a_refused_call_changes_nothing() -> None:
    usage = TokenUsage()
    with pytest.raises(TypeError):
        usage.add(input_tokens=5, othr=1)
    with pytest.raises(TypeError):
        usage.add(5)
    assert usage.input_tokens == 0
    usage.add(input_tokens=5)
    assert usage.input_tokens == 5
