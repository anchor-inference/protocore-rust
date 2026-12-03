# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions the query-b parity asks of the pin and of the wheel.

Run as a script it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument), asks every case of ``CASES`` and prints one JSON object: case name
-> answer. Collected by pytest it asks nothing; ``test_query_b_parity.py``
runs it twice and compares.

A case is a function of a fresh engine (``QueryEngine`` built from the
public constructor, the same in both) that returns what the private name
answered and, where the name changes the engine, what the engine reads
afterwards. An answer is ``["ok", value]`` or ``["raised", type, text]``.
"""
from __future__ import annotations

import enum
import json
import sys
import warnings
from types import SimpleNamespace
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


#: Keys whose values are the clock's, not the function's.
VOLATILE = frozenset({"created_at"})


def plain(value: Any) -> Any:
    """A value both worlds can compare as JSON."""
    from protocore.runtime.events.envelope import TurnEvent

    if isinstance(value, TurnEvent):
        return {"type": plain(value.type), "run_id": value.run_id, "payload": plain(value.payload)}
    if hasattr(value, "model_dump"):
        return plain(value.model_dump(mode="json"))
    if isinstance(value, enum.Enum):
        return plain(value.value)
    if isinstance(value, dict):
        # A message's creation time is the clock's, different in two processes.
        return {str(k): plain(v) for k, v in value.items() if k not in VOLATILE}
    if isinstance(value, (frozenset, set)):
        return ["<set>", *sorted(plain(v) for v in value)]
    if isinstance(value, tuple):
        return ["<tuple>", *[plain(v) for v in value]]
    if isinstance(value, list):
        return [plain(v) for v in value]
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    if hasattr(value, "__next__"):
        return ["<iter>", *[plain(v) for v in value]]
    return repr(value)


#: The configuration of a subagent's engine.
CHILD = {"parent_run_id": "p", "root_run_id": "p", "subagent_id": "a", "run_depth": 1}


def engine(*, rc: dict | None = None, **config: Any):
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

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="t",
            session_id="s",
            model_name="m",
            rc=LoopConstants(model_context_window=4096, **(rc or {})),
            **config,
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def q():
    from protocore.runtime import query

    return query


def types():
    from protocore.contracts import types as t

    return t


def call(name: str, **arguments: Any):
    from protocore.contracts.types import ToolCall

    return ToolCall(id=name + "-1", name=name, arguments=arguments)


def text(role: str, body: str, **metadata: Any):
    t = types()
    return t.Message(role=t.MessageRole(role), content_blocks=[t.TextBlock(text=body)], metadata=metadata)


def use(call_id: str, name: str, arguments: Any):
    t = types()
    return t.Message(
        role=t.MessageRole.assistant,
        content_blocks=[t.ToolUseBlock(tool_call_id=call_id, name=name, arguments_json=json.dumps(arguments))],
    )


def result(call_id: str, *, is_error: bool = False, body: str = "ok"):
    t = types()
    return t.Message(
        role=t.MessageRole.tool,
        content_blocks=[t.ToolResultBlock(tool_call_id=call_id, content=body, is_error=is_error)],
    )


ARTICLE = "Lorem ipsum dolor sit amet. " * 200


def worked_history(answer: str):
    """A run that wrote a long file and then answered."""
    return [
        text("user", "write the article"),
        use("w1", "Write", {"file_path": "out/article.md", "content": ARTICLE}),
        result("w1"),
        use("w2", "Write", {"file_path": "out/notes.md", "content": "short"}),
        result("w2", is_error=True),
        use("w3", "AppendFile", {"file_path": "out/article.md", "content": "tail"}),
        result("w3"),
        text("assistant", answer),
    ]


# ---------------------------------------------------------------- the cases

COUNTERS = [
    ("_output_recoveries_spent", "_reset_output_recoveries", "_max_output_recovery_count"),
    ("_reasoning_cut_rounds_spent", "_reset_reasoning_cut_rounds", "_reasoning_length_cut_count"),
    ("_transient_retries_spent", "_reset_transient_retries", "_transient_stream_retry_count"),
    ("_truncation_recoveries_spent", "_reset_truncation_recoveries", "_tool_call_truncated_recovery_count"),
    ("_post_tool_nudges_spent", "_reset_post_tool_nudges", "_post_tool_empty_nudge_count"),
    (None, "_reset_empty_rounds", "_consecutive_empty_responses"),
    (None, "_reset_loop_guard_nudges", "_loop_guard_nudge_count"),
]


def counter_case(spent, reset, attribute, foreign):
    def case():
        e = SimpleNamespace(**{attribute: 3}) if foreign else engine()
        setattr(e, attribute, 3)
        seen = [getattr(q(), spent)(e)] if spent else []
        out = getattr(q(), reset)(e)
        seen += [out, getattr(e, attribute)]
        if spent:
            seen.append(getattr(q(), spent)(e))
        return seen

    return case


CASES: dict[str, Any] = {}
for spent, reset, attribute in COUNTERS:
    CASES[f"counter.{reset}"] = counter_case(spent, reset, attribute, False)
    CASES[f"counter.{reset}.foreign"] = counter_case(spent, reset, attribute, True)


def latch(name, attribute, *, foreign=False):
    def case():
        e = SimpleNamespace(**{attribute: False}) if foreign else engine()
        return [getattr(q(), name)(e), getattr(e, attribute)]

    return case


CASES["latch._pin_terminal_backstop"] = latch("_pin_terminal_backstop", "_terminal_backstop_turn_active")
CASES["latch._pin_terminal_backstop.foreign"] = latch(
    "_pin_terminal_backstop", "_terminal_backstop_turn_active", foreign=True
)
CASES["latch._spend_short_answer_repair"] = latch("_spend_short_answer_repair", "_finalize_prose_gate_used")
CASES["latch._spend_short_answer_repair.foreign"] = latch(
    "_spend_short_answer_repair", "_finalize_prose_gate_used", foreign=True
)


def restore_reasoning():
    e = engine()
    e._reasoning_recovery_effort = "low"
    e._reasoning_recovery_thinking_enabled = False
    out = q()._restore_reasoning_after_cut(e)
    return [out, e._reasoning_recovery_effort, e._reasoning_recovery_thinking_enabled]


CASES["_restore_reasoning_after_cut"] = restore_reasoning


def release_forced():
    e = engine()
    e._terminal_only_active = True
    return [q()._release_forced_terminal_call(e), e._terminal_only_active]


CASES["_release_forced_terminal_call"] = release_forced
CASES["_release_pointer_answer_repair.idle"] = lambda: q()._release_pointer_answer_repair(engine())


def release_pointer_spent():
    e = engine(rc={"finalize_prose_gate_pointer_max_repair_attempts": 1})
    e.history = worked_history("See out/article.md.")
    e._pointer_answer_repair_attempts = 1
    first = q()._release_pointer_answer_repair(e)
    second = q()._release_pointer_answer_repair(e)
    return [first, second, e._pointer_answer_repair_released]


CASES["_release_pointer_answer_repair.spent"] = release_pointer_spent


# Events -------------------------------------------------------------------


def errors():
    from protocore.contracts.llm import LLMProviderError, LLMRateLimitError

    return {
        "value": ValueError("boom"),
        "rate": LLMRateLimitError("slow down"),
        "provider": LLMProviderError("bad gateway", retryable=True),
        "empty": RuntimeError(),
    }


CASES["_policy_continue_prompt_event"] = lambda: q()._policy_continue_prompt_event(engine(), 2, 1234)
CASES["_policy_reasoning_cut_event"] = lambda: q()._policy_reasoning_cut_event(engine(), 1, "thinking=off", 0, None)
CASES["_policy_reasoning_cut_event.stream_cut"] = lambda: q()._policy_reasoning_cut_event(
    engine(), 2, "reasoning_effort=low", 77, "reasoning_only"
)
for key in ("value", "rate", "provider", "empty"):
    CASES[f"_policy_fallback_event.{key}"] = (
        lambda key=key: q()._policy_fallback_event(engine(), "m2", errors()[key], "rate_limit" if key == "rate" else None)
    )
    CASES[f"_policy_transient_retry_event.{key}"] = (
        lambda key=key: q()._policy_transient_retry_event(engine(), "timeout", 2, 0.25, errors()[key])
    )
    CASES[f"_model_changed_event.{key}"] = (
        lambda key=key: q()._model_changed_event(engine(), "m", "m2", reason="fallback", exc=errors()[key], error_class="x")
    )
    CASES[f"_reason_permits_provider_advance.{key}"] = (
        lambda key=key: q()._reason_permits_provider_advance(errors()[key])
    )
CASES["_model_changed_event.no_exc"] = lambda: q()._model_changed_event(engine(), "m", "m2", reason="operator")
CASES["_policy_truncation_result_event"] = lambda: q()._policy_truncation_result_event(engine(), "c1", "cut short")
CASES["_policy_message_stop"] = lambda: q()._policy_message_stop(engine(), "end_turn")
CASES["_policy_state_change"] = lambda: q()._policy_state_change(engine(), "why")
CASES["_policy_state_payload_event"] = lambda: q()._policy_state_payload_event(
    engine(), {"from": "a", "to": "b", "nested": {"k": [1, 2.5, None]}}
)
CASES["_policy_loop_guard_event"] = lambda: q()._policy_loop_guard_event(engine(), "repeat", 1, 40)
CASES["_policy_log_stream_failure"] = lambda: q()._policy_log_stream_failure(engine(), ValueError("x"))
CASES["_policy_log_stream_crash"] = lambda: q()._policy_log_stream_crash(engine(), KeyError("k"))
CASES["_policy_commit_usage.off"] = lambda: q()._policy_commit_usage(engine(), kind="llm", success=False)
CASES["_tokens_used_payload"] = lambda: q()._tokens_used_payload(engine())


def run_settled(enabled: bool):
    def case():
        e = engine(rc={"run_settled_enabled": enabled})
        return [q()._maybe_run_settled_event(e), q()._maybe_run_settled_event(e)]

    return case


CASES["_maybe_run_settled_event.on"] = run_settled(True)
CASES["_maybe_run_settled_event.off"] = run_settled(False)


# Pure ---------------------------------------------------------------------

for name in ("Read", "tool:Read", "tool:", "", "tool:tool:x", "Tool:Read"):
    CASES[f"_strip_tool_name_prefix.{name}"] = lambda name=name: q()._strip_tool_name_prefix(name)
for reason in ("timeout", "", "a" * 200, "bad\nline", "ok-token_1.2 x", 5, None, "<b>"):
    CASES[f"_safe_finalization_reason_suffix.{reason!r}"[:80]] = (
        lambda reason=reason: q()._safe_finalization_reason_suffix(reason)
    )
for body, cut in (("hello world", 5), ("hello", 0), ("hello", 5), ("hello", 9), ("héllo wörld", 3), ("", 0), ("abc", -1)):
    CASES[f"_split_answer_text_blocks.{body}.{cut}"] = (
        lambda body=body, cut=cut: q()._split_answer_text_blocks(body, cut)
    )
CASES["_restored_queue_text"] = lambda: q()._restored_queue_text(
    [SimpleNamespace(text="  one "), SimpleNamespace(text="   "), SimpleNamespace(text="two\n")]
)
CASES["_restored_queue_text.empty"] = lambda: q()._restored_queue_text([])
CASES["_record_nothing"] = lambda: q()._record_nothing()


def budget_after(turn_budget, extra_turn, max_messages, idx):
    def case():
        outcome = SimpleNamespace(turn_budget=turn_budget, extra_turn=extra_turn)
        return q()._turn_budget_after(outcome, max_messages, SimpleNamespace(assistant_message_idx=idx))

    return case


for args in ((7, False, 3, 1), (None, True, 3, 5), (None, True, 9, 5), (None, False, 3, 5), (0, True, 3, 5)):
    CASES[f"_turn_budget_after.{args}"] = budget_after(*args)


def policy_digest():
    from protocore.contracts.tool_registry import ToolVisibilityPolicy

    return [
        q()._tool_policy_digest(ToolVisibilityPolicy()),
        q()._tool_policy_digest(ToolVisibilityPolicy(visible={"b", "a"}, blocked={"x"}, pinned={"p"})),
    ]


CASES["_tool_policy_digest"] = policy_digest


def merge_metadata():
    state = SimpleNamespace(run_metadata={"a": 1, "protocore.secret": 2, "tool_call_id": 3, "b": [1]})
    target = {"a": 0, "keep": True}
    out = q()._merge_run_metadata_into(target, state)
    return [out, target]


CASES["_merge_run_metadata_into"] = merge_metadata


def refuses():
    t = types()
    key = t.SYNTHETIC_RECOVERY_METADATA_KEY
    return [
        q()._refuses_answer(text("user", "x", **{key: t.SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR})),
        q()._refuses_answer(text("assistant", "x", **{key: t.SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR})),
        q()._refuses_answer(text("user", "x", **{key: "other"})),
        q()._refuses_answer(text("user", "x")),
    ]


CASES["_refuses_answer"] = refuses


# Readers ------------------------------------------------------------------

CASES["_soft_stop_turn_budget"] = lambda: [q()._soft_stop_turn_budget(engine(), 4), q()._soft_stop_turn_budget(engine(rc={"soft_stop_max_turns": 1}), -1)]
CASES["_provider_call_category"] = lambda: [
    q()._provider_call_category(engine()),
    q()._provider_call_category(engine(**CHILD)),
]
CASES["_observability_context"] = lambda: q()._observability_context(
    engine(**CHILD, cache_key="ck"), call_purpose="run", call_category="agent_call"
)


def budget_reached(cap, seq, parent):
    def case():
        rc = {"subagent_tool_call_soft_cap" if parent else "leader_tool_call_soft_cap": cap}
        e = engine(rc=rc, **(CHILD if parent else {}))
        e._tool_call_ledger_seq = seq
        return q()._tool_call_budget_reached(e)

    return case


for args in ((0, 5, False), (3, 2, False), (3, 3, False), (2, 9, True)):
    CASES[f"_tool_call_budget_reached.{args}"] = budget_reached(*args)
def budget_left(cap, seq, parent, **rc):
    def case():
        key = "subagent_tool_call_soft_cap" if parent else "leader_tool_call_soft_cap"
        e = engine(rc={key: cap, **rc}, **(CHILD if parent else {}))
        e._tool_call_ledger_seq = seq
        return [q()._tool_call_soft_cap(e), q()._tool_calls_left_in_budget(e)]

    return case


for args in ((0, 5, False), (10, 4, False), (10, 10, False), (10, 15, False), (2, 1, True)):
    CASES[f"_tool_calls_left_in_budget.{args}"] = budget_left(*args)
CASES["_tool_calls_left_in_budget.wind_down_off"] = budget_left(10, 4, False, soft_stop_enabled=False)
for expected, name in ((None, None), (None, "Read"), ("final_answer", None), ("final_answer", "final_answer"), ("final_answer", "Read")):
    CASES[f"_tool_call_continues_run.{expected}.{name}"] = (
        lambda expected=expected, name=name: q()._tool_call_continues_run(engine(expected_terminal_tool=expected), name)
    )


def history_case(fn, answer="See out/article.md for the article.", *, rc=None, **config):
    def case():
        e = engine(rc=rc, **config)
        e.history = worked_history(answer)
        return fn(e)

    return case


POINTER_RC = {"workspace_visible_to_user": False}
for label, answer in (("pointer", "See out/article.md for the article."), ("full", ARTICLE), ("other", "Done, see nothing.")):
    CASES[f"_pointer_answer_evidence.{label}"] = history_case(lambda e: q()._pointer_answer_evidence(e), answer, rc=POINTER_RC)
    CASES[f"_visible_answer_after_work.{label}"] = history_case(
        lambda e: q()._visible_answer_after_work(e, "final_answer"), answer
    )
    CASES[f"_terminal_answer_delivered.{label}"] = history_case(
        lambda e: q()._terminal_answer_delivered(e), answer, expected_terminal_tool="final_answer"
    )
    CASES[f"_preserve_completed_answer_on_stream_error.{label}"] = history_case(
        lambda e: q()._preserve_completed_answer_on_stream_error(e), answer, expected_terminal_tool="final_answer"
    )
CASES["_pointer_answer_evidence.visible"] = history_case(lambda e: q()._pointer_answer_evidence(e), rc={"workspace_visible_to_user": True})
CASES["_run_written_content_by_path"] = history_case(lambda e: q()._run_written_content_by_path(e))
CASES["_run_written_content_by_path.no_names"] = history_case(
    lambda e: q()._run_written_content_by_path(e), rc={"terminal_tool_nudge_file_write_tool_names": ()}
)
CASES["_run_did_non_terminal_work"] = history_case(
    lambda e: [q()._run_did_non_terminal_work(e, "final_answer"), q()._run_did_non_terminal_work(e, "Write")]
)
CASES["_run_did_non_terminal_work.empty"] = lambda: q()._run_did_non_terminal_work(engine(), "final_answer")
CASES["_this_run_model_turns"] = history_case(lambda e: q()._this_run_model_turns(e))


def model_turns_identity():
    e = engine()
    e.history = worked_history("answer")
    turns = q()._this_run_model_turns(e)
    return [any(t is m for m in e.history) for t in turns]


CASES["_this_run_model_turns.identity"] = model_turns_identity
CASES["_trailing_tool_results"] = history_case(lambda e: q()._trailing_tool_results(e))


def trailing_results():
    e = engine()
    e.history = worked_history("answer")[:-1]
    return q()._trailing_tool_results(e)


CASES["_trailing_tool_results.tail"] = trailing_results
CASES["_pointer_answer_repair_budget_spent"] = lambda: [
    q()._pointer_answer_repair_budget_spent(engine()),
    q()._pointer_answer_repair_budget_spent(engine(rc={"finalize_prose_gate_pointer_max_repair_attempts": 0})),
]
for arguments in ('{"file_path": "a.md", "content": "xyz"}', '{"file_path": " a.md ", "content": "é"}', '{"content": "x"}',
                  '{"file_path": "a", "content": ""}', "not json", "[1]", '{"file_path": "", "content": "x"}', None, 5):
    CASES[f"_parse_write_call.{arguments}"] = lambda arguments=arguments: q()._parse_write_call(engine(), arguments)

CALLS = {
    "write": lambda: call("Write", file_path="out/a.md", content="abc"),
    "nopath": lambda: call("Write", content="abc"),
    "empty": lambda: call("Write", file_path="out/a.md", content=""),
    "read": lambda: call("Read", file_path="x"),
    "keep": lambda: call("Read", file_path="x", keep=True),
    "keep_str": lambda: call("Read", file_path="x", keep="true"),
}
for label, make in CALLS.items():
    CASES[f"_truncated_call_state_path.{label}"] = lambda make=make: q()._truncated_call_state_path(engine(), make())
    CASES[f"_truncated_call_path.{label}"] = lambda make=make: q()._truncated_call_path(engine(), make())
    CASES[f"_salvage_truncated_content.{label}"] = lambda make=make: q()._salvage_truncated_content(make())


def pinned(make):
    def case():
        e = engine()
        q()._pin_keep_flag(e, make())
        return sorted(e._pinned_tool_result_ids)

    return case


for label in ("keep", "keep_str", "read"):
    CASES[f"_pin_keep_flag.{label}"] = pinned(CALLS[label])
CASES["_truncated_call_paths"] = lambda: q()._truncated_call_paths(
    engine(), [CALLS["write"](), CALLS["nopath"](), CALLS["write"](), CALLS["read"]()]
)


def chunk_success(make):
    def case():
        e = engine()
        e._truncation_recovery_prompt_counts = {"out/a.md": 2}
        out = q()._record_chunk_write_success(e, make())
        return [out, sorted(e._mid_chunked_write_paths), dict(e._truncation_recovery_prompt_counts)]

    return case


for label in ("write", "nopath", "read"):
    CASES[f"_record_chunk_write_success.{label}"] = chunk_success(CALLS[label])
CASES["_run_chunkable_write_names"] = lambda: q()._run_chunkable_write_names(engine())
CASES["_tool_content_schema.unknown"] = lambda: q()._tool_content_schema(engine(), "Nope")
CASES["_tool_content_schema.empty"] = lambda: q()._tool_content_schema(engine(), "")
CASES["_terminal_tool_registered"] = lambda: [
    q()._terminal_tool_registered(engine()),
    q()._terminal_tool_registered(engine(expected_terminal_tool="final_answer")),
]
CASES["_resolve_pre_dispatch_terminal_veto.none"] = lambda: q()._resolve_pre_dispatch_terminal_veto(engine(), CALLS["read"]())
for label, text_ in (("short", "Hi."), ("long", "Let me look at that. " * 40 + "The answer is 42.")):
    for complete in (False, True):
        CASES[f"_settled_narration_split.{label}.{complete}"] = (
            lambda text_=text_, complete=complete: q()._settled_narration_split(
                engine(rc={"delegated_answer_narration_split_enabled": True}), text_, complete=complete
            )
        )
CASES["_text_delta_events"] = lambda: q()._text_delta_events(engine(), "held text", block_idx=2)
CASES["_text_delta_events.empty"] = lambda: q()._text_delta_events(engine(), "", block_idx=0)


def rules(**attributes):
    def case():
        e = SimpleNamespace(**attributes)
        return [q()._rule_project_roots(e), q()._rule_file_tuples(e)]

    return case


CASES["_rule_files.none"] = rules()
CASES["_rule_files.given"] = rules(rule_project_roots=["/a", 3], rule_files=[("/a/AGENTS.md", "x"), ["b", 2]])
CASES["_rule_files.empty"] = rules(rule_project_roots=None, rule_files=[])
CASES["_rule_files.engine"] = lambda: [q()._rule_project_roots(engine()), q()._rule_file_tuples(engine())]


# Rounds -------------------------------------------------------------------


def dumped_history(e):
    return [m.model_dump(mode="json") for m in e.history]


def interrupt_view(interrupt):
    data = interrupt.to_dict()
    return {k: data.get(k) for k in ("kind", "tool_call_id", "tool_name")}


def park(tool_name, event):
    def case():
        from protocore.runtime.events.types import EventType
        from protocore.runtime.events.envelope import TurnEvent

        e = engine()
        evt = (
            TurnEvent(type=EventType.TOOL_CALL_PENDING, run_id="run-1", payload={"tool_name": "Bash", "x": 1})
            if event
            else None
        )
        interrupt = q()._park_pause_interrupt(e, "c1", event=evt, tool_name=tool_name)
        return [interrupt_view(interrupt), [interrupt_view(i) for i in e.pending_interrupts]]

    return case


for tool_name, with_event in (("Ask", False), ("", True), ("", False)):
    CASES[f"_park_pause_interrupt.{tool_name or 'none'}.{with_event}"] = park(tool_name, with_event)


def partial(text_, reasoning, calls):
    def case():
        from protocore.contracts.types import ToolCall

        e = engine()
        result = q()._StreamAttemptResult()
        if text_:
            result.append_text(text_)
        if reasoning:
            result.append_reasoning(reasoning)
        result.tool_calls = [ToolCall(id="t1", name="Read", arguments={"p": "é"})] if calls else []
        out = q()._persist_partial_attempt_to_history(e, result)
        return [out, dumped_history(e)]

    return case


for args in (("hello", "", False), ("", "", False), ("", "thinking", True), ("text", "r", True)):
    CASES[f"_persist_partial_attempt_to_history.{args}"] = partial(*args)


def strip_repeat(text_):
    def case():
        holder = SimpleNamespace(text_buffer=text_, reasoning_buffer="")
        e = engine(rc={"loop_guard_enabled": True})
        hit = q()._strip_stream_repeat(e, holder)
        native = q()._StreamAttemptResult()
        native.append_text(text_)
        native_hit = q()._strip_stream_repeat(e, native)
        return [hit, vars(holder), native_hit, native.text_buffer, native.reasoning_buffer]

    return case


CASES["_strip_stream_repeat.plain"] = strip_repeat("An ordinary answer.")
CASES["_strip_stream_repeat.loop"] = strip_repeat("Start. " + "the same sentence again and again. " * 60)


def pair_orphans():
    e = engine()
    e.history = [text("user", "go"), use("o1", "Read", {"p": 1}), use("o2", "Read", {"p": 2}), result("o2")]
    out = q()._policy_pair_orphan_tool_calls(e)
    return [out, dumped_history(e)]


CASES["_policy_pair_orphan_tool_calls"] = pair_orphans
CASES["_policy_pair_orphan_tool_calls.clean"] = lambda: [q()._policy_pair_orphan_tool_calls(engine()), []]


def step_settings(forced):
    def case():
        from protocore.contracts.llm import LLMRequest

        e = engine()
        request = LLMRequest(model="m", messages=[text("user", "hi")], max_tokens=100)
        settings = q()._record_step_settings(e, request, tool_surface_digest="d1", forced_tool=forced)
        dumped = settings.model_dump(mode="json")
        # The rules mark is keyed by a secret drawn per process, and the
        # settings' digest covers it.
        assert dumped.pop("rules_mark") == e._tool_rules_mark
        dumped.pop("digest")
        return dumped

    return case


CASES["_record_step_settings.none"] = step_settings(None)
CASES["_record_step_settings.forced"] = step_settings("final_answer")


def outcome(call_, *, success=True, content="done"):
    from protocore.runtime.tool_dispatch import DispatchOutcome

    return DispatchOutcome(tool_call=call_, success=success, content=content, is_error=not success)


def outcome_view(o):
    return {
        "id": o.tool_call.id,
        "success": o.success,
        "content": o.content,
        "is_error": o.is_error,
        "error_kind": plain(o.error_kind),
        "metadata": plain(o.metadata),
    }


def replay(success):
    def case():
        c = CALLS["read"]()
        return outcome_view(q()._replay_dispatch_state(engine(), c, outcome(c, success=success)))

    return case


CASES["_replay_dispatch_state.ok"] = replay(True)
CASES["_replay_dispatch_state.failed"] = replay(False)
CASES["_report_skill_catalog_drift"] = lambda: q()._report_skill_catalog_drift(engine(), "block")


def tree_budget():
    e = engine()
    first = q()._resolve_subagent_tree_budget(e)
    second = q()._resolve_subagent_tree_budget(e)
    return [type(first).__name__, first is second]


CASES["_resolve_subagent_tree_budget"] = tree_budget
CASES["_resolve_subagent_tree_permit"] = lambda: q()._resolve_subagent_tree_permit(engine())


def rewrite(success):
    def case():
        from protocore.runtime.events.types import EventType
        from protocore.runtime.events.envelope import TurnEvent

        c = CALLS["read"]()
        events = [
            TurnEvent(
                type=EventType.TOOL_RESULT,
                run_id="run-1",
                payload={"tool_call_id": c.id, "success": True, "content_blocks": [{"type": "text", "text": "old"}]},
            ),
            TurnEvent(type=EventType.TOOL_RESULT, run_id="run-1", payload={"tool_call_id": "other"}),
        ]
        return q()._rewrite_deferred_tool_result_events(events, outcome(c, success=success, content="new"))

    return case


CASES["_rewrite_deferred_tool_result_events.ok"] = rewrite(True)
CASES["_rewrite_deferred_tool_result_events.failed"] = rewrite(False)
CASES["_run_work_delegation_refusal.read"] = lambda: q()._run_work_delegation_refusal(engine(), CALLS["read"]())
CASES["_run_work_refusal_text"] = lambda: q()._run_work_refusal_text(engine(), CALLS["read"](), "child_runs")


def refusal_dispatch():
    events, o = q()._run_work_refusal_dispatch(engine(), CALLS["read"](), "no budget", "child_runs")
    return [events, outcome_view(o)]


CASES["_run_work_refusal_dispatch"] = refusal_dispatch


def stamp(tool_name):
    def case():
        metadata = {"keep": 1}
        out = q()._stamp_advertised_tools(metadata, engine(), tool_name)
        return [out, metadata]

    return case


CASES["_stamp_advertised_tools.read"] = stamp("Read")


# Coroutines and generators ------------------------------------------------


def awaited(make):
    import asyncio

    async def go():
        return await make()

    return asyncio.run(go())


def drained(make):
    import asyncio

    async def go():
        return [event async for event in make()]

    return asyncio.run(go())


def manifest():
    from protocore.contracts.llm import LLMRequest

    return awaited(lambda: q()._manifest_request(engine(), LLMRequest(model="m", messages=[]), call_purpose="run"))


CASES["_manifest_request.no_sink"] = manifest
CASES["_merge_pinned_skills.empty"] = lambda: (lambda e: awaited(lambda: q()._merge_pinned_skills(e, e.skills, [])))(engine())
CASES["_resolve_skill_bundle.missing"] = lambda: (
    lambda e: awaited(lambda: q()._resolve_skill_bundle(e, e.skills, "nope"))
)(engine())

class RecordingSkillStore:
    """A host's own skill store, not the engine's and not an ``ISkillStore``
    subclass: it records what the function asked of it."""

    def __init__(self, *, load_error: type[BaseException] | None = None, subset_error: bool = False) -> None:
        from protocore.tests_support.adapters import InMemorySkillStore

        self.inner = InMemorySkillStore()
        self.calls: list[list[Any]] = []
        self.load_error = load_error
        self.subset_error = subset_error

    async def load(self, account_id, skill_id):
        self.calls.append(["load", account_id, skill_id])
        if self.load_error is not None:
            raise self.load_error(skill_id)
        return await self.inner.load(account_id, skill_id)

    async def list_subset(self, account_id, names):
        self.calls.append(["list_subset", account_id, list(names)])
        if self.subset_error:
            raise RuntimeError("subset down")
        return await self.inner.list_subset(account_id, names)


def foreign_store(skill: str, **store_options: Any):
    def case():
        import asyncio

        from protocore.contracts.types import SkillManifest

        e = engine(account_id="acct")
        store = RecordingSkillStore(**store_options)
        manifest = SkillManifest(id="sk-1", name="alpha", description="the first")
        asyncio.run(store.inner.upsert("acct", manifest, "alpha body"))
        bundle = awaited(lambda: q()._resolve_skill_bundle(e, store, skill))
        own = awaited(lambda: e.skills.list("acct"))
        return [bundle, store.calls, own]

    return case


CASES["_resolve_skill_bundle.foreign_by_id"] = foreign_store("sk-1")
CASES["_resolve_skill_bundle.foreign_by_name"] = foreign_store("alpha")
CASES["_resolve_skill_bundle.foreign_missing"] = foreign_store("nope")
CASES["_resolve_skill_bundle.foreign_load_fails"] = foreign_store("alpha", load_error=RuntimeError)
CASES["_resolve_skill_bundle.foreign_subset_fails"] = foreign_store("alpha", subset_error=True)
for name in ("_persist_live_control", "_reload_live_control", "_populate_discovered_rules"):
    CASES[name] = lambda name=name: awaited(lambda: getattr(q(), name)(engine()))


def intent():
    from protocore.runtime.intent import IntentRecord

    return IntentRecord(operation_id="op", tool_name="Read", tool_call_id="read-1", reserved_result_ids=[], replay="never")


CASES["_record_outcome_started.no_store"] = lambda: awaited(
    lambda: q()._record_outcome_started(engine(), CALLS["read"](), intent())
)
CASES["_record_outcome_finished.no_store"] = lambda: awaited(
    lambda: q()._record_outcome_finished(engine(), CALLS["read"](), intent(), outcome(CALLS["read"]()))
)


def hook():
    from protocore.contracts.types import HookEvent

    return awaited(lambda: q()._safe_hook_invoke(engine(), HookEvent.user_prompt_submit, {"x": 1}))


CASES["_safe_hook_invoke"] = hook


def turn_context():
    messages = [text("user", "hi")]
    out, added = awaited(lambda: q()._with_turn_context(engine(), messages))
    return [out, added, out[0] is messages[0], out is messages]


CASES["_with_turn_context"] = turn_context


def over_cap():
    e = engine()
    events = drained(lambda: q()._refuse_call_over_cap(e, CALLS["read"]()))
    return [events, dumped_history(e)]


CASES["_refuse_call_over_cap"] = over_cap
CASES["_settle_interrupted_tool_intents.none"] = lambda: drained(lambda: q()._settle_interrupted_tool_intents(engine()))


def salvage():
    e = engine()
    events = drained(lambda: q()._salvage_truncated_write_to_disk(e, CALLS["write"](), "partial"))
    return [[evt.type.value for evt in events], len(e.history)]


CASES["_salvage_truncated_write_to_disk.unregistered"] = salvage


def background_wakes():
    out = awaited(lambda: q()._maybe_place_background_wakes(engine()))
    return [list(out.task_ids), out.detached_reason]


CASES["_maybe_place_background_wakes"] = background_wakes


# ----------------------------------------------------------------- the runner


def ask(case) -> list:
    try:
        return ["ok", plain(case())]
    except BaseException as error:  # noqa: BLE001 - the answer is the error
        return ["raised", type(error).__name__, str(error)]


def main() -> None:
    answers = {name: ask(case) for name, case in CASES.items()}
    json.dump(answers, sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
