#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the policies area, recorded on the pinned package.

Run with the interpreter of the pinned upstream package; it writes
``export/gate/golden/policies.jsonl``, which
``crates/protocore/tests/golden_policies.rs`` replays on the crate:

    python export/gate/golden_cases/policies.py --out export/gate/golden/policies.jsonl
    python export/gate/golden_cases/policies.py --check

One JSON object per line: ``{"case", "fn", "input", "output"}``. Inputs are
deterministic (no clock, no random id): a floating-point value that JSON
cannot carry is ``{"float": "nan"|"inf"|"-inf"}``; a Python value that is not
JSON is ``{"py": "bool"|"none"|"str"|"list"|"dict", ...}``.

``fn`` is one of the pure functions of the area: ``parse_deadline_seconds``,
``consumed_deadline_seconds``, ``restore_deadline_clock``, ``usage_script``,
``usage_from_dict``, ``ledger_script``, ``lane_script``, ``telemetry``,
``repeating_tail_cut``, ``inspect_stream_repeat``, ``tool_fingerprint``,
``identical_tool_should_block``, ``execution_profile``, ``plan_tool_schema``,
``validated_plan_args``, ``plan_fallback_instruction``, ``parse_plan_text``,
``plan_max_tokens``, ``plan_usage``, ``plan_turn``.
"""
from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/policies.py", "policies.jsonl", ["--out", "{out}"],
                           to_file=True))

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.contracts.tool_roles import ToolArgumentSlot, ToolRole, ToolRoleMap
from protocore.runtime import (
    deadline_clock,
    execution_profile,
    lanes,
    loop_guard,
    loop_strategies,
    telemetry,
    usage,
    usage_ledger,
)

OUT = Path(__file__).resolve().parents[1] / "golden" / "policies.jsonl"

CASES: list[dict[str, Any]] = []


def case(name: str, fn: str, input: dict[str, Any], output: Any) -> None:
    CASES.append({"case": name, "fn": fn, "input": input, "output": output})


def rc(overrides: dict[str, Any]) -> LoopConstants:
    return LoopConstants(**overrides)


def num(spec: Any) -> Any:
    """A number a case spells as JSON, back to the Python value."""
    if isinstance(spec, dict) and "float" in spec:
        return float(spec["float"])
    if isinstance(spec, dict) and "py" in spec:
        return {"bool": lambda: spec["v"], "none": lambda: None, "str": lambda: spec["v"],
                "list": lambda: [1]}[spec["py"]]()
    return spec


def err(exc: BaseException) -> dict[str, str]:
    return {"error": type(exc).__name__, "message": str(exc)}


# --------------------------------------------------------------------------
# deadline_clock

VALUES: list[Any] = [
    0, 1, 7, -1, 0.0, 5.5, -0.5, {"float": "nan"}, {"float": "inf"}, {"float": "-inf"},
    {"py": "bool", "v": True}, {"py": "bool", "v": False}, {"py": "none"}, {"py": "str", "v": "5"},
    {"py": "list"},
]
for i, spec in enumerate(VALUES):
    try:
        out: Any = {"ok": deadline_clock.parse_deadline_seconds(num(spec), field_name="f")}
    except deadline_clock.InvalidDeadlineSnapshot as exc:
        out = err(exc)
    case(f"deadline_parse_{i}", "parse_deadline_seconds", {"value": spec}, out)

for i, (started, now) in enumerate([(0.0, 99.0), (10.0, 4.0), (10.0, 14.5), (10.0, 10.0), (0.5, 0.25), (3.0, 1e9)]):
    case(f"deadline_consumed_{i}", "consumed_deadline_seconds", {"started": started, "now": now},
         deadline_clock.consumed_deadline_seconds(started_monotonic=started, now_monotonic=now))

EPOCHS = [0.0, 900.0, 1000.0, 2000.0, 1e9, {"float": "nan"}, -3.0, {"py": "none"}]
ELAPSED = [0.0, 30.0, 100.0, 12.5, {"float": "inf"}, {"py": "bool", "v": True}]
for i, epoch in enumerate(EPOCHS):
    for j, elapsed in enumerate(ELAPSED):
        for k, (wall, mono) in enumerate([(1000.0, 50.0), (500.0, 0.0), (1e9 + 5, 123.25)]):
            try:
                r = deadline_clock.restore_deadline_clock(
                    persisted_epoch=num(epoch), persisted_elapsed=num(elapsed), now_wall=wall, now_monotonic=mono)
                out = {"ok": [r.epoch, r.monotonic_anchor, r.elapsed_seconds]}
            except deadline_clock.InvalidDeadlineSnapshot as exc:
                out = err(exc)
            case(f"deadline_restore_{i}_{j}_{k}", "restore_deadline_clock",
                 {"epoch": epoch, "elapsed": elapsed, "wall": wall, "mono": mono}, out)

# --------------------------------------------------------------------------
# usage


def usage_obs(u: usage.TokenUsage) -> dict[str, Any]:
    return {"dict": u.to_dict(), "turn_total": u.this_turn_total(), "hit_rate": u.this_turn_cache_hit_rate()}


for name, ops in {
    "usage_empty": [],
    "usage_adds": [["add", 10, 4, 3, 2], ["add", 1, 1, 1, 1]],
    "usage_reset": [["add", 10, 4, 3, 2], ["reset"], ["add", 5, 5, 0, 0]],
    "usage_hit": [["add", 25, 0, 75, 0]],
    "usage_all_hit": [["add", 0, 0, 5, 0]],
    "usage_negative": [["add", -3, 0, 0, 0]],
    "usage_cache_only": [["add", 0, 7, 0, 9]],
}.items():
    u = usage.TokenUsage()
    seen = [usage_obs(u)]
    for op in ops:
        if op[0] == "add":
            u.add(input_tokens=op[1], output_tokens=op[2], cache_read_tokens=op[3], cache_creation_tokens=op[4])
        else:
            u.reset_turn()
        seen.append(usage_obs(u))
    case(name, "usage_script", {"ops": ops}, seen)

for i, data in enumerate([
    {}, {"output_tokens": 7}, {"input_tokens": 3.9, "output_tokens": "12", "cache_read_tokens": True,
                               "cache_creation_tokens": " 1_000 ", "this_turn_input": -2.5},
    {"input_tokens": "x"}, {"input_tokens": None}, {"input_tokens": ""}, {"input_tokens": "1__0"},
    {"input_tokens": "1.5"}, {"input_tokens": "+7"}, {"input_tokens": "-9"}, {"input_tokens": [1]},
    {"input_tokens": 1, "output_tokens": 2, "cache_read_tokens": 3, "cache_creation_tokens": 4,
     "this_turn_input": 5, "this_turn_output": 6, "this_turn_cache_read": 7, "this_turn_cache_creation": 8},
]):
    try:
        out = {"ok": usage.TokenUsage.from_dict(data).to_dict()}
    except (TypeError, ValueError) as exc:
        out = err(exc)
    case(f"usage_from_dict_{i}", "usage_from_dict", {"data": data}, out)

# --------------------------------------------------------------------------
# usage_ledger

for enabled in (False, True):
    for name, ops in {
        "empty": [],
        "one": [["a", "r", 1, 2, True, None]],
        "retry": [["llm", "r", 5, 0, False, None], ["llm", "r", 5, 3, True, "op"]],
        "four": [["a", "r", 1, 1, True, None]] * 4,
        "mixed": [["a", "r", 1, 2, True, None], ["b", "q", 10, 20, False, "x"]],
    }.items():
        rows: list[usage_ledger.UsageRow] = []
        for kind, run_id, i_tok, o_tok, ok, op_id in ops:
            rows = usage_ledger.append_usage(rows, kind=kind, run_id=run_id, input_tokens=i_tok,
                                             output_tokens=o_tok, success=ok, operation_id=op_id,
                                             rc=rc({"usage_ledger_enabled": enabled}))
        case(f"ledger_{name}_{enabled}", "ledger_script", {"enabled": enabled, "ops": ops},
             {"rows": [r.to_dict() for r in rows], "total": usage_ledger.session_total(rows),
              "from_0": [r.seq for r in usage_ledger.from_seq(rows, 0)],
              "from_2": [r.seq for r in usage_ledger.from_seq(rows, 2)],
              "from_9": [r.seq for r in usage_ledger.from_seq(rows, 9)]})
for enabled in (False, True):
    try:
        usage_ledger.refuse_ledger_when_disabled(enabled)
        out = {"ok": None}
    except ValueError as exc:
        out = err(exc)
    case(f"ledger_refuse_{enabled}", "ledger_script", {"refuse": enabled}, out)

# --------------------------------------------------------------------------
# lanes


def lane_state(items: list[lanes.Lane]) -> list[dict[str, Any]]:
    return [x.to_dict() for x in items]


def run_lanes(enabled: bool, cap: int, ops: list[list[Any]]) -> list[Any]:
    current: list[lanes.Lane] = []
    log: list[Any] = []
    conf = rc({"lanes_enabled": enabled, "lanes_max_per_session": cap})
    for op in ops:
        try:
            if op[0] == "create":
                current = lanes.create_lane(current, lane_id=op[1], cursor=op[2], model="m",
                                            toolset=tuple(op[3]), rc=conf)
            elif op[0] == "ensure_main":
                current = lanes.ensure_main(current, model="gpt", toolset=("x",))
            elif op[0] == "acquire":
                current = lanes.acquire_lane(current, op[1], op[2])
            elif op[0] == "release":
                current = lanes.release_lane(current, op[1], op[2])
            elif op[0] == "diverge":
                current = lanes.mark_diverged(current, op[1])
            elif op[0] == "lock_raw":
                for item in current:
                    if item.lane_id == op[1]:
                        item.locked_by = op[2]
            log.append({"state": lane_state(current), "blocks": lanes.reviewer_blocks_main(current)})
        except ValueError as exc:
            log.append(err(exc))
    return log


for name, (enabled, cap, ops) in {
    "disabled": (False, 4, [["create", "a", 0, []]]),
    "create": (True, 4, [["create", "rev", 3, ["t"]], ["create", "rev", 0, []], ["create", "main", 0, []]]),
    "full": (True, 2, [["create", "a", 0, []], ["create", "b", 0, []]]),
    "acquire": (True, 4, [["create", "a", 0, []], ["acquire", "a", "o1"], ["acquire", "a", "o1"],
                          ["acquire", "a", "o2"], ["acquire", "zz", "o"], ["release", "a", "o2"],
                          ["release", "a", "o1"], ["acquire", "a", "o2"]]),
    "empty_owner": (True, 4, [["create", "a", 0, []], ["lock_raw", "a", ""], ["acquire", "a", "o2"]]),
    "reviewer": (True, 4, [["create", "a", 0, []], ["acquire", "main", "o"], ["acquire", "a", "o"],
                           ["diverge", "a"], ["release", "main", "o"], ["acquire", "a", "p"]]),
    "reviewer_diverged_unlocked": (True, 4, [["create", "a", 0, []], ["acquire", "a", "o"], ["diverge", "a"]]),
    "ensure_main": (True, 4, [["ensure_main"], ["create", "a", 1, ["q"]], ["ensure_main"]]),
    "empty_main_owner": (True, 4, [["create", "a", 0, []], ["lock_raw", "main", ""], ["lock_raw", "a", ""]]),
}.items():
    case(f"lanes_{name}", "lane_script", {"enabled": enabled, "cap": cap, "ops": ops},
         run_lanes(enabled, cap, ops))

# --------------------------------------------------------------------------
# telemetry

for enabled in (False, True):
    for span_name in ("run", "turn", "step", "tool", "compact", "hook", "bogus", ""):
        try:
            s = telemetry.start_span(span_name, rc=rc({"telemetry_spans_enabled": enabled}), run_id="r1", n=3)
            marked = telemetry.mark_recovery(s, intent_id="i-1")
            out = {"span": None if s is None else s.to_dict(), "marked": None if marked is None else marked.to_dict()}
        except ValueError as exc:
            out = err(exc)
        case(f"telemetry_{span_name or 'empty'}_{enabled}", "telemetry",
             {"enabled": enabled, "name": span_name}, out)
for key in ("session_id", "lane_id", "operation_id", "run_id", "tool", "", "Run_Id"):
    case(f"telemetry_label_{key or 'empty'}", "telemetry", {"label": key}, telemetry.is_prometheus_safe_label(key))

# --------------------------------------------------------------------------
# loop_guard

BUFFERS = [
    "", "a b a b", "x" * 40, "intro the quick brown fox jumps the quick brown fox jumps the quick brown fox jumps",
    "start alpha beta alpha beta alpha beta", "ab ab ab ab", "the quick brown fox then something else the quick brown fox",
    "w1 w2 w3 w4 w1 w2 w3 w4", "go\n\tgo   go   go", "aa\u00a0bb\u2003aa\u00a0bb", "aa\u200bbb aa\u200bbb",
    "think " * 9, "reasoning about the plan reasoning about the plan reasoning about the plan",
    "x y x y x y x y x y x y x y x y x y x y x y x y x y x y x y x y x y",
    "\u044f\u0437\u044b\u043a \u043f\u043b\u0430\u043d \u044f\u0437\u044b\u043a \u043f\u043b\u0430\u043d \u044f\u0437\u044b\u043a \u043f\u043b\u0430\u043d",
    "one two three", "same same same same same same same same same same same same",
]
for i, buf in enumerate(BUFFERS):
    for min_chars, window in [(24, 32), (2, 4), (4, 8), (1, 2), (0, 0), (5, -1), (1, 100)]:
        kept, stripped = loop_guard.repeating_tail_cut(buf, min_chars=min_chars, window_tokens=window)
        case(f"guard_cut_{i}_{min_chars}_{window}", "repeating_tail_cut",
             {"buffer": buf, "min_chars": min_chars, "window": window}, [kept, stripped])
for i, (t, r) in enumerate([(b, c) for b in BUFFERS[:8] for c in ("", "plain", BUFFERS[3], BUFFERS[12])]):
    for enabled in (False, True):
        new_t, new_r, hit = loop_guard.inspect_stream_repeat(t, r, rc({"loop_guard_enabled": enabled}))
        case(f"guard_inspect_{i}_{enabled}", "inspect_stream_repeat",
             {"text": t, "reasoning": r, "enabled": enabled},
             [new_t, new_r, None if hit is None else [hit.kind, hit.nudge_index, hit.stripped_chars, hit.fingerprint]])

ARGS: list[Any] = [
    '{"b": 1, "a": [1, 2]}', '{"z": "\u00e9", "a": null}', "ls -la", "", '"abc"', "[1,  2]", "5", "null", "true",
    "1.50", '{"a": NaN}', '{"a": 1e400}', '{"a": 10000000000000000000000}', '{bad json', '[{"b":2,"a":1}]',
    {"b": 1, "a": 2}, {"k": {"y": 1, "x": [3, {"b": 0, "a": 0}]}}, [1, {"b": 2, "a": 1}], 7, None, "plain", True,
    2.5, {"u": "\u044f"}, {},
]
for i, args in enumerate(ARGS):
    for name in ("Read", ""):
        case(f"guard_fp_{i}_{name or 'empty'}", "tool_fingerprint", {"name": name, "args": args},
             loop_guard.canonical_tool_fingerprint(name, args))
for enabled in (False, True):
    for limit in (1, 3):
        for seen in (0, 1, 2, 3, 5):
            counts = {"t:{}": seen}
            case(f"guard_block_{enabled}_{limit}_{seen}", "identical_tool_should_block",
                 {"enabled": enabled, "limit": limit, "counts": counts},
                 loop_guard.identical_tool_should_block(
                     "t:{}", counts, rc({"loop_guard_enabled": enabled, "loop_guard_identical_tool_limit": limit})))

# --------------------------------------------------------------------------
# execution_profile

ROLE_MAPS = {
    "none": ToolRoleMap.declare({}, argument_aliases={}),
    "conventional": ToolRoleMap.declare(
        {"Read": [ToolRole.reads_path], "Write": [ToolRole.writes_path], "Bash": [ToolRole.runs_shell],
         "Plan": [ToolRole.records_plan], "Edit": [ToolRole.edits_path]},
        argument_aliases={ToolArgumentSlot.path: ["path"]}),
}
POLICIES = {
    "empty": ([], [], [], []),
    "visible": (["Read", "Write", "Other"], [], [], []),
    "blocked": ([], ["Old"], [], []),
    "pinned": ([], [], ["Read", "Write", "Misc"], []),
    "forced": ([], [], [], ["Write", "Plan", "Misc", "Read"]),
    "all": (["Read", "Grep", "Write"], ["Bash"], ["Read", "Edit", "Zed"], ["Edit", "Grep", "Q"]),
}
for rname, rm in ROLE_MAPS.items():
    for pname, (vis, blk, pin, forced) in POLICIES.items():
        for profile in ("plan", "deep", ""):
            for enabled, tools in [(True, "Read,Glob,Grep,WebFetch,AskUser"), (True, "Read, Plan"), (True, "Zed"),
                                   (False, "Read")]:
                conf = rc({"execution_profile_plan_enabled": enabled, "execution_profile_plan_tools": tools})
                got = execution_profile.apply_execution_profile(
                    ToolVisibilityPolicy(visible=set(vis), blocked=set(blk), pinned=set(pin),
                                         forced_pinned=frozenset(forced)),
                    profile=profile, rc=conf, roles=rm)
                case(f"profile_{rname}_{pname}_{profile or 'empty'}_{enabled}_{tools[:4]}", "execution_profile",
                     {"roles": rname, "policy": [vis, blk, pin, forced], "profile": profile,
                      "enabled": enabled, "tools": tools},
                     {"visible": sorted(got.visible), "blocked": sorted(got.blocked), "pinned": sorted(got.pinned),
                      "forced_pinned": sorted(got.forced_pinned),
                      "write_class": sorted(execution_profile.write_class(rm)),
                      "forbids": [execution_profile.plan_forbids(n, profile=profile, rc=conf)
                                  for n in ("Read", "Write", "Plan", "Zed")]})
for i, raw in enumerate(["", " a, b ,,c ,", " , ", "a", "a,a,b"]):
    case(f"profile_csv_{i}", "execution_profile", {"csv": raw}, sorted(execution_profile.parse_csv_names(raw)))

# --------------------------------------------------------------------------
# loop_strategies

SURFACES = [["Read"], ["Read", "Write", "Bash"], ["\u0447\u0442\u0435\u043d\u0438\u0435", "Edit"]]
for i, names in enumerate(SURFACES):
    for summary in (False, True):
        case(f"plan_schema_{i}_{summary}", "plan_tool_schema", {"names": names, "summary": summary},
             loop_strategies.plan_tool_schema(names, summary))
        case(f"plan_instruction_{i}_{summary}", "plan_fallback_instruction", {"names": names, "summary": summary},
             loop_strategies._plan_fallback_instruction(names, summary))
        td = loop_strategies._plan_tool_definition(names, summary)
        case(f"plan_tool_definition_{i}_{summary}", "plan_tool_schema",
             {"names": names, "summary": summary, "definition": True}, td.model_dump(mode="json"))

LONG = "s" * 280
RAWS: list[Any] = [
    None, {}, {"plan": ["a"], "next_tool": "Read", "task_complete": False},
    {"plan": [], "next_tool": "Read", "task_complete": False},
    {"plan": ["a", 1], "next_tool": "Read", "task_complete": False},
    {"plan": "a", "next_tool": "Read", "task_complete": False},
    {"plan": ["a"], "next_tool": "Nope", "task_complete": False},
    {"plan": ["a"], "next_tool": 5, "task_complete": False},
    {"plan": ["a"], "next_tool": "Read", "task_complete": "yes"},
    {"plan": ["a"], "next_tool": "Read", "task_complete": 1},
    {"plan": ["a"], "next_tool": "Read"},
    {"plan": ["a", "b"], "next_tool": "Read", "task_complete": True, "extra": 1},
    {"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": "why"},
    {"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": LONG},
    {"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": LONG + "x"},
    {"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": 5},
    {"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": None},
    {"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": ""},
]
for i, raw in enumerate(RAWS):
    for summary in (False, True):
        case(f"plan_valid_{i}_{summary}", "validated_plan_args",
             {"raw": raw, "names": ["Read", "Write"], "summary": summary},
             loop_strategies.DeepStrategy._validated_plan_args(raw, ["Read", "Write"], summary))

TEXTS = [
    "", "   ", "no json here", '{"plan": ["a"]}', 'prefix {"plan": ["a"], "next_tool": "Read"} suffix',
    '<think>x {"a": 1}</think>{"b": 2}', '```json\n{"plan": ["x"]}\n```', '{"a": 1} {"b": 2}', "[1, 2]",
    '{"a": {"b": [1, 2]}}', '{bad', '<think>never closed {"a": 1}', "Thinking Process:\n\n{\"k\": 1}",
    '{"s": "\u044f\u0437\u044b\u043a"}',
]
for i, text in enumerate(TEXTS):
    case(f"plan_parse_{i}", "parse_plan_text", {"text": text}, loop_strategies._parse_plan_text(text))


class _Budgets:
    def __init__(self, max_context: int) -> None:
        self.max_context = max_context


for i, (window, ratio, budgets) in enumerate([
    (200000, 0.15, None), (200000, 0.15, 8000), (65536, 0.001, None), (131072, 0.333, None),
    (200000, 0.5, 0), (131072, 0.1, 4096), (300000, 0.25, None),
]):
    conf = rc({"model_context_window": window, "llm_output_max_tokens_ratio": ratio})
    engine = SimpleNamespace(config=SimpleNamespace(rc=conf))
    ctx = SimpleNamespace(budgets=None if budgets is None else _Budgets(budgets))
    case(f"plan_max_tokens_{i}", "plan_max_tokens",
         {"window": window, "ratio": ratio, "budgets": budgets}, loop_strategies._plan_max_tokens(engine, ctx))


class _Ledger:
    def __init__(self, log: list[Any]) -> None:
        self.log = log

    def charge_tokens(self, *, input_tokens: int, output_tokens: int) -> None:
        self.log.append(["charge", input_tokens, output_tokens])


for i, u in enumerate([
    {}, {"input_tokens": 10, "output_tokens": 5}, {"cache_read_input_tokens": 7, "input_tokens": 1},
    {"cache_read_tokens": 4}, {"cached_tokens": 3}, {"cache_read_input_tokens": 0, "cache_read_tokens": 9},
    {"cache_read_input_tokens": 0, "cache_read_tokens": 0, "cached_tokens": 2},
    {"cache_creation_input_tokens": 6}, {"input_tokens": "8", "output_tokens": 2.7},
    {"input_tokens": None}, {"cache_creation_input_tokens": None}, {"input_tokens": "x"},
    {"cache_read_input_tokens": "5"}, {"cache_read_input_tokens": None, "cache_read_tokens": 3},
]):
    log: list[Any] = []
    engine = SimpleNamespace(
        total_usage=SimpleNamespace(add=lambda **kw: log.append(["add", kw])),
        run_state=SimpleNamespace(ensure_run_work_ledger=lambda _rc: _Ledger(log)),
        config=SimpleNamespace(rc=rc({}), tenant_id="ten", cache_observer=SimpleNamespace(
            record_run_cache_hit_rate=lambda **kw: log.append(["observe", kw]))))
    try:
        loop_strategies.DeepStrategy._record_plan_usage(engine, u)
        out = {"ok": log}
    except (TypeError, ValueError) as exc:
        out = {**err(exc), "log": log}
    case(f"plan_usage_{i}", "plan_usage", {"usage": u}, out)


class _History(list):
    pass


for i, (plan, stash) in enumerate([
    ({"plan": ["a", "b"], "next_tool": "Read", "task_complete": False}, None),
    ({"plan": ["a"], "next_tool": "Read", "task_complete": True, "reasoning_summary": "why"}, None),
    ({"plan": ["\u0448\u0430\u0433"], "next_tool": "Read", "task_complete": False}, "native CoT"),
    ({"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": "  "}, "   "),
    ({"plan": ["a"], "next_tool": "", "task_complete": False}, ""),
    ({"plan": ["a"], "next_tool": None, "task_complete": False}, None),
    ({"plan": "bad", "next_tool": "Read", "task_complete": 0}, None),
    ({"plan": ["a"], "next_tool": "Read", "task_complete": False, "reasoning_summary": ""}, ""),
]):
    eng = SimpleNamespace(history=_History(), turn_id=lambda: "turn-9", new_tool_call_id=lambda: "call-1")
    if stash is not None:
        eng._deep_plan_reasoning = stash
    strat = loop_strategies.DeepStrategy()
    payload = strat._reasoning_step_payload(eng, plan)
    strat._append_plan_turn(eng, plan)
    msgs = []
    for m in eng.history:
        d = m.model_dump(mode="json")
        d.pop("created_at", None)
        msgs.append(d)
    case(f"plan_turn_{i}", "plan_turn", {"plan": plan, "stash": stash},
         {"payload": payload, "messages": msgs, "stash_cleared": not hasattr(eng, "_deep_plan_reasoning")})


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args()
    with args.out.open("w", encoding="utf-8") as fh:
        for item in CASES:
            fh.write(json.dumps(item, ensure_ascii=False) + "\n")  # insertion order: it is part of the answer


if __name__ == "__main__":
    main()
