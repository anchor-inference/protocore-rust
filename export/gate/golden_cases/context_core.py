#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the context area's history functions, asked of the pin.

Run with the interpreter of the gate's lock and the pinned checkout on
``sys.path``; it writes ``export/gate/golden/context_core.jsonl``, which
``crates/protocore/tests/golden_context_core.rs`` replays on the crate:

    python export/gate/golden_cases/context_core.py --out <file>
    python export/gate/golden_cases/context_core.py --check

One JSON object per line: ``{"case", "kind", "input", "observed"}``. A
history is a list of ``Message.model_dump(mode="json")`` with fixed
``created_at`` (``null`` in a later case of the same
history: the previous case's); a role map is ``{"roles": {name: [role]}, "aliases": {slot:
[name]}}``; a set is written as a sorted list. Histories come from a few
hand-written scenarios and from seeded random transcripts (paths spelled
several ways, reads, writes that fail or are still in flight, pins by id and
by metadata), so the cases do not depend on the run.
"""
from __future__ import annotations

import sys
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    # Ask the pin again and compare with the file in the tree (the gate runs this).
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/context_core.py", "context_core.jsonl", ["--out", "{out}"],
                           to_file=True))

sys.path.insert(0, str(Path(__file__).resolve().parent))

from _context_golden import (  # noqa: E402
    msg,
    dump_history,
    random_transcript,
    role_map,
    role_map_json,
    rc_with,
    scenario_transcripts,
    write_cases,
)

from protocore.prompts import bundled_prompt_provider  # noqa: E402
from protocore.runtime.context import carrier as cr  # noqa: E402
from protocore.runtime.context import ledger as lg  # noqa: E402
from protocore.runtime import result_eviction as ev  # noqa: E402

from protocore.contracts.types import TextBlock as _Text  # noqa: E402
from protocore.contracts.types import ToolResultBlock as _Result  # noqa: E402
from protocore.contracts.types import ToolUseBlock as _Use  # noqa: E402


def lg_text(text):
    return _Text(text=text)


def lg_use(call_id, name, args):
    import json
    return _Use(tool_call_id=call_id, name=name, arguments_json=json.dumps(args))


def lg_result(call_id, content, **fields):
    return _Result(tool_call_id=call_id, content=content, **fields)


OUT = Path(__file__).resolve().parents[1] / "golden" / "context_core.jsonl"

ROLE_MAPS = {
    "none": ({}, {}),
    "default": ({"Read": ["reads_path"], "Write": ["writes_path"], "Edit": ["edits_path"],
                 "Append": ["appends_path"], "Grep": ["searches_workspace"], "Seal": ["finalizes_path"]}, {}),
    "aliased": ({"cat": ["reads_path"], "put": ["writes_path"], "patch": ["edits_path"]},
                {"path": ["target", "file_path"]}),
    "readers_only": ({"Read": ["reads_path"], "Grep": ["searches_workspace"]}, {}),
}


def eviction_cases(cases: list[dict]) -> None:
    prompts = bundled_prompt_provider()
    transcripts = scenario_transcripts() + [random_transcript(seed) for seed in range(24)]
    rc_variants = (
        ("defaults", {}),
        ("named", {"result_eviction_tool_names": ["Read", "cat"]}),
        ("no_keep_marked", {"result_eviction_keep_marked": False}),
        ("disabled", {"result_eviction_enabled": False}),
    )
    for name, history, pinned in transcripts:
        dumped = dump_history(history)
        for map_name, (roles_spec, aliases_spec) in ROLE_MAPS.items():
            roles = role_map(roles_spec, aliases_spec)
            invalidated = ev.pins_invalidated_by_writes(history, roles=roles)
            is_pinned = {}
            for message in history:
                for block in message.content_blocks:
                    if type(block).__name__ == "ToolResultBlock":
                        is_pinned[block.tool_call_id] = [
                            ev.is_pinned_result(block, pinned, keep_marked=keep, invalidated_ids=invalidated)
                            for keep in (True, False)
                        ]
            evictions = {}
            for rc_name, overrides in rc_variants:
                rc = rc_with(overrides)
                view, evicted = ev.evict_history_for_llm(history, rc, prompts, pinned, roles)
                evictions[rc_name] = {
                    "rc": overrides,
                    "rewritten": [[i, m.model_dump(mode="json")] for i, (m, o) in enumerate(zip(view, history))
                                  if m is not o],
                    "length": len(view),
                    "evicted": evicted,
                    "evictable": sorted(ev.evictable_tool_names(rc, roles)),
                }
            cases.append({
                "case": f"eviction/{name}/{map_name}",
                "kind": "eviction",
                "input": {"history": dumped if map_name == "none" else None,
                          "roles": role_map_json(roles_spec, aliases_spec), "pinned": sorted(pinned)},
                "observed": {
                    "invalidated": sorted(invalidated),
                    "tool_names": ev.tool_names_by_call_id(history),
                    "is_pinned": is_pinned,
                    "evictions": evictions,
                },
            })


def line_cap_cases(cases: list[dict]) -> None:
    texts = ["", "one", "a\nb\nc", "a\r\nb\rc\n", "x\n" * 7, "a\x0bb\x0cc\x1cd\u2028e\x85f", "\n\n\n"]
    for text in texts:
        cases.append({
            "case": f"line_cap/{text!r}",
            "kind": "apply_line_cap",
            "input": {"text": text},
            "observed": {str(cap): ev.apply_line_cap(text, cap) for cap in (-1, 0, 1, 2, 3, 10)},
        })


REPLIES = [
    "", "   ", "plain text with no heading\nsecond line",
    "## Progress\nDid A.\n## Facts & values\n- port 8080 at 10.0.0.1:8080\n- path /srv/app/main.py\n## Open\nNothing.",
    "**Progress**: half done\n__Failures__ - none\n# Decisions and constraints\nUse uv.\nOpen questions remain",
    "<think>hidden</think>## Progress\nok",
    "<think>never closed ## Progress\nlost",
    "```markdown\n## Notes\nfenced\n```",
    '{"summary": "## Progress\\nfrom json"}',
    '{"progress": "a", "facts": "b", "empty": " "}',
    '{"summary": "## Facts and values\\nhalf a val',
    "## Progress\r\n" + "word " * 400 + "\n## Facts and values\n" + "\n".join(f"- id-{i} = v{i}.{i}.{i}" for i in range(80)),
    "Summarise the transcript below for a later turn of the same agent.\n## Progress\nreal line",
    "## Open\n" + "Ж" * 900,
]

INSTRUCTION = ("Summarise the transcript below for a later turn of the same agent. "
               "Keep every exact value. Short.")


def carrier_cases(cases: list[dict]) -> None:
    for index, reply in enumerate(REPLIES):
        answers = []
        for budget in (8, 60, 400):
            for truncated in (False, True):
                rc = rc_with({})
                c = cr.read_carrier(reply, budget_tokens=budget, rc=rc, truncated=truncated,
                                    instruction=INSTRUCTION if index % 2 else "")
                answers.append({"budget": budget, "truncated": truncated, "instruction": bool(index % 2),
                                "text": c.text, "tokens": c.tokens, "sections": list(c.sections),
                                "headed": c.headed, "clamped": c.clamped, "recovered": c.recovered,
                                "echoed_lines": c.echoed_lines})
        cases.append({"case": f"carrier/{index}", "kind": "carrier", "input": {"reply": reply},
                      "observed": answers})
    for kind in ("summary", "fold", "digest"):
        cases.append({"case": f"carrier_header/{kind}", "kind": "carrier_header",
                      "input": {"kind": kind},
                      "observed": [cr.carrier_header(messages=3, kind=kind, pointer=p) for p in ("", "blob x")]})
    cases.append({"case": "summary_budget", "kind": "summary_budget", "input": {},
                  "observed": [[b, c, cr.summary_output_budget(b, rc_with({}), ceiling=c), cr.request_max_tokens(b)]
                               for b in (0, 10, 999, 50_000) for c in (1, 300, 4000)]})


TEXTS = [
    "See https://example.com/a?b=1, then 10.0.0.1:8080 and v1.2.3-rc.1 or 2.0.0a26.",
    "uuid 123e4567-e89b-12d3-a456-426614174000 hash 5e0f073 deadbeef01 at 2026-11-03T09:34:00Z",
    "files ~/x/y.py ./a/b/c src/main.rs a.b.c.example.org @handle_x run-42 TICKET_9 12345 1999",
    "path /etc/nginx/sites-available/default.conf: line one\nline two 77\nline three 78\nunique zebra",
    "Привет /srv/данные/файл.txt id-15 ok",
    "",
]


def ledger_cases(cases: list[dict]) -> None:
    for index, text in enumerate(TEXTS):
        cases.append({"case": f"identifiers/{index}", "kind": "identifiers", "input": {"text": text},
                      "observed": {"tool": lg.extract_identifiers(text, from_tool_output=True),
                                   "model": lg.extract_identifiers(text, from_tool_output=False),
                                   "distinct": lg.distinct_lines(text, limit=3)}})
    roles_spec = {"Read": ["reads_path"], "Write": ["writes_path"], "Plan": ["records_plan"], "Ask": ["asks_user"]}
    roles = role_map(roles_spec, {})
    for name, history, _pinned in scenario_transcripts() + [random_transcript(s) for s in range(6)]:
        extra = [
            msg(90, "user", [lg_text("Please deploy to 10.1.2.3:443 and keep /srv/app untouched.")]),
            msg(91, "assistant", [lg_use("p1", "Plan", {"steps": ["a", "b"], "goal": "ship v2.1.0"}),
                                  lg_use("q1", "Ask", {"question": "Which port, 8080 or 9090?"})]),
            msg(92, "tool", [lg_result("q1", "9090 please", metadata={"protocore.operator_words": True}),
                             lg_result("p1", "Traceback: boom at /srv/app/x.py:12", is_error=True)]),
        ]
        full = history + extra
        ledger = lg.Ledger()
        ledger.absorb(full, roles=roles, is_operator=lambda m: True,
                      skip=lambda m: False, source="the session transcript")
        renders = {str(b): ledger.render(rc_with({}), budget_tokens=b) for b in (40, 200, 2000)}
        merged = lg.Ledger.from_dict(ledger.to_dict())
        merged.merge(lg.Ledger.from_dict({"files": {"z": "read"}, "errors": ["x: y"], "operator": ["old words"]}))
        cases.append({"case": f"ledger/{name}", "kind": "ledger",
                      "input": {"history": dump_history(full), "roles": role_map_json(roles_spec, {})},
                      "observed": {"state": ledger.to_dict(), "renders": renders,
                                   "default_render": ledger.render(rc_with({})),
                                   "merged": merged.to_dict()}})


# ---- the compaction tiers, with a scripted summariser and blob store ------

import asyncio  # noqa: E402
import dataclasses  # noqa: E402
import hashlib  # noqa: E402
import json  # noqa: E402
import random  # noqa: E402

from protocore.contracts.llm import LLMContextWindowExceeded, LLMResponse  # noqa: E402
from protocore.contracts.types import Message, MessageRole, StopReason  # noqa: E402
from protocore.runtime.context import compaction as cp  # noqa: E402

TENANT = "tenant-a"
TIER_RC = {
    "compaction_keep_recent_turns": 4,
    "compaction_force_keep_recent_turns": 1,
    "compaction_summary_min_unit_tokens": 30,
    "compaction_summary_group_max_tokens": 600,
    "compaction_summariser_parallelism": 2,
    "compaction_fold_min_messages": 2,
    "compaction_fold_min_tokens": 20,
    "compaction_fold_keep_operator_turns": 1,
    "compaction_mask_keep_recent_results": 2,
    "compaction_mask_min_tokens": 20,
    "compaction_summary_failed_unit_max_attempts": 1,
}
TIER_RC_VARIANTS = (
    ("tight", TIER_RC),
    ("ungrouped", {**TIER_RC, "compaction_summary_group_max_tokens": 0,
                   "compaction_summariser_parallelism": 3}),
    ("protect_off", {**TIER_RC, "compaction_protect_first_user_turn": False,
                     "compaction_fold_keep_operator_turns": 0, "compaction_summariser_input_max_tokens": 300,
                     "model_context_window": 4000}),
)


class ScriptedStore:
    """An in-memory blob store whose references are content addresses; a
    reference starting with ``lost/`` raises on read, a tenant ``down`` on write."""

    def __init__(self) -> None:
        self.blobs: dict[str, bytes] = {}
        self.puts: list[dict] = []

    async def put(self, tenant_id, content, *, content_type="application/octet-stream", metadata=None):
        if tenant_id == "down":
            raise OSError("store is down")
        sha = hashlib.sha256(content).hexdigest()
        ref = f"{tenant_id}/{sha}"
        self.blobs[ref] = content
        self.puts.append({"tenant": tenant_id, "sha256": sha, "size": len(content), "content_type": content_type,
                          "metadata": metadata or {}})
        from protocore.contracts.blob import BlobMetadata
        return BlobMetadata(ref=ref, tenant_id=tenant_id, content_type=content_type, size_bytes=len(content),
                            sha256=sha, metadata=metadata or {})

    async def get(self, tenant_id, ref):
        if ref.startswith("lost/") or ref not in self.blobs:
            raise KeyError(ref)
        return self.blobs[ref]


def scripted_reply(text: str) -> tuple[str, str] | BaseException:
    """The summariser's answer to a request whose user message is ``text``."""
    if "PLEASE_FAIL_TRANSPORT" in text:
        return RuntimeError("connection reset")
    if "PLEASE_TOO_LARGE" in text:
        return LLMContextWindowExceeded("summariser window")
    if "PLEASE_TIMEOUT" in text:
        return TimeoutError("slow")
    if "PLEASE_EMPTY" in text:
        return ("<think>only thoughts</think>", "end_turn")
    if "PLEASE_JSON" in text:
        return ('{"summary": "## Progress\\nRecovered from json."}', "end_turn")
    if "PLEASE_VERBOSE" in text:
        return ("## Progress\n" + "word " * 4000, "end_turn")
    digest = hashlib.sha256(text.encode("utf-8")).hexdigest()[:12]
    lines = text.count("\n")
    if "PLEASE_TRUNCATE" in text:
        return (f"## Progress\nHalf of {digest}\n## Facts & values\n- cut he", "max_tokens")
    if "PLEASE_UNHEADED" in text:
        return (f"Just prose about {digest}.", "end_turn")
    return (f"## Progress\nCondensed {lines} lines ({digest}).\n## Facts & values\n- /srv/app/main.py\n"
            f"## Open\nNothing.", "end_turn")


class ScriptedLLM:
    def __init__(self) -> None:
        self.calls: list[dict] = []

    async def complete_text(self, request):
        user = request.messages[-1].text
        self.calls.append({"model": request.model, "max_tokens": request.max_tokens,
                           "temperature": request.temperature, "extra": request.extra,
                           "system": request.messages[0].text, "user_sha256": hashlib.sha256(user.encode()).hexdigest(),
                           "user_head": user[:120], "user_chars": len(user)})
        reply = scripted_reply(user)
        if isinstance(reply, BaseException):
            raise reply
        text, stop = reply
        return LLMResponse(message=Message(role=MessageRole.assistant, content_blocks=[_Text(text=text)]),
                           stop_reason=StopReason(stop))


def _dump(history):
    out = []
    for message in history:
        dumped = message.model_dump(mode="json")
        dumped.pop("created_at", None)
        out.append(dumped)
    return out


def _result_of(result):
    if result is None:
        return None
    data = dataclasses.asdict(result)
    return {k: (list(v) if isinstance(v, tuple) else v) for k, v in data.items()}


def compaction_transcript(seed: int):
    """A seeded working session: task, rounds of calls with small and large
    outputs, steers, a nudge, seeded and reference turns, earlier summaries."""
    rng = random.Random(1000 + seed)
    index = 0
    history = []

    def add(role, blocks, **fields):
        nonlocal index
        history.append(msg(index, role, blocks, **fields))
        index += 1

    if rng.random() < 0.5:
        add("user", [_Text(text="<environment_context>cwd=/srv/app</environment_context>\n" + "env " * rng.randint(5, 400))],
            metadata={"protocore.compaction_reference": True})
    if rng.random() < 0.4:
        add("user", [_Text(text="earlier run: fix the parser")], metadata={"protocore.session_history_seed": True})
        add("assistant", [_Text(text="done with the parser in /srv/app/parse.py")],
            metadata={"protocore.session_history_seed": True})
    add("user", [_Text(text="Refactor /srv/app/main.py and keep port 8080. " + rng.choice(["", "PLEASE_JSON"]))])
    markers = [""] * 14 + ["PLEASE_FAIL_TRANSPORT", "PLEASE_TOO_LARGE", "PLEASE_EMPTY", "PLEASE_TRUNCATE",
               "PLEASE_UNHEADED", "PLEASE_TIMEOUT", "PLEASE_VERBOSE"]
    for turn in range(rng.randint(6, 16)):
        roll = rng.random()
        if roll < 0.12:
            add("user", [_Text(text=f"steer {turn}: use uv, not pip")])
            continue
        if roll < 0.18:
            add("user", [_Text(text="[runtime] continue with the task")],
                metadata={"protocore.synthetic_recovery": "nudge"})
            continue
        if roll < 0.32:
            for k in range(rng.randint(1, 3)):
                body = (f"<compacted-turn id='k{seed}{turn}{k}' messages='3' kind='summary'>\n[Compacted context: "
                        f"3 messages]\n## Progress\nearlier {turn}.{k} " + "done " * rng.randint(1, 40)
                        + "\n</compacted-turn>")
                add("user", [_Text(text=body)], metadata={"protocore.compaction_summary": True})
            if rng.random() < 0.6:
                add("user", [_Text(text=f"operator note {turn}: {rng.choice(markers)} keep 10.0.0.{turn}:443")])
            continue
        calls = []
        for k in range(rng.choice([1, 1, 2])):
            call_id = f"c{seed}_{turn}_{k}"
            name = rng.choice(["Read", "Write", "Grep", "Shell"])
            calls.append(lg_use(call_id, name, {"path": f"/srv/app/m{turn}.py", "note": rng.choice(markers)}))
        blocks = [_Text(text=f"Step {turn}: working on m{turn}.py {rng.choice(markers)}")] + calls
        fields = {}
        if rng.random() < 0.3:
            fields["reasoning_content"] = "thinking " * rng.randint(1, 60)
        add("assistant", blocks, **fields)
        results = []
        for call in calls:
            size = rng.choice([3, 20, 80, 400])
            content = "\n".join(f"line {i} of {call.tool_call_id} value=v{i % 7}" for i in range(size))
            extra = {}
            if rng.random() < 0.15:
                extra["is_error"] = True
            results.append(lg_result(call.tool_call_id, content, **extra))
        add("tool", results)
    add("assistant", [_Text(text="Now checking the tests.")])
    return f"session{seed}", history


async def _tiers(name, history, rc_name, overrides, roles, roles_spec, cases, first):
    rc = rc_with(overrides)
    store = ScriptedStore()
    llm = ScriptedLLM()
    observed = {}
    work = list(history)
    observed["units"] = [[u.anchor_idx, list(u.indices)] for u in cp._build_summarisation_units(
        work, cp._effective_eligible_upper(work, rc.compaction_keep_recent_turns, None, rc))]
    observed["fold_spans"] = [list(s) for s in cp._fold_spans(work, len(work), rc)]
    observed["first_user"] = cp._first_user_turn_index(work)
    observed["operators"] = list(cp._operator_turn_indices(work))
    observed["has_work"] = {
        "tier1": cp.tier1_has_work(work, rc, truncation_threshold_tokens=200, mask_by_age=True),
        "tier2": cp.tier2_has_work(work, cp.CompactionState(), rc),
        "tier3": cp.tier3_has_work(work, rc),
        "floor": cp.floor_has_work(work, rc),
    }
    observed["removable"] = sorted(cp.removable_indices(work, rc))
    observed["render"] = cp.render_span_for_summary(
        work, rc, tool_names=lg_names(work), originals={}, max_tokens=400)
    ledger = lg.Ledger()
    state = cp.CompactionState()
    t1 = await cp.run_tier1_truncation(work, store, TENANT, rc, 200, mask_by_age=True, ledger=ledger)
    observed["tier1"] = {"result": _result_of(t1), "history": _dump(work)}
    recorded = []

    async def record(request):
        recorded.append(request.messages[-1].text[:80])

    t2 = await cp.run_tier2_summarisation(work, llm, state, rc, model_name="summariser", record_request=record,
                                          blob_store=store, tenant_id=TENANT, ledger=ledger, roles=roles)
    observed["tier2"] = {"result": _result_of(t2), "history": _dump(work),
                         "state": {"summarised": sorted(state.summarised_turn_ids),
                                   "failed": state.failed_anchor_keys}}
    t2b = await cp.run_tier2_summarisation(work, llm, state, rc, model_name="summariser", blob_store=store,
                                           tenant_id=TENANT, retry_failed_units=True)
    observed["tier2_retry"] = {"result": _result_of(t2b), "failed": state.failed_anchor_keys}
    t3 = await cp.run_tier3_fold(work, llm, state, rc, model_name="summariser", blob_store=store,
                                 tenant_id=TENANT, ledger=ledger, roles=roles)
    observed["tier3"] = {"result": _result_of(t3), "history": _dump(work)}
    target = cp.estimate_history_tokens(work, rc) // 2
    floor = await cp.run_floor(work, rc, free_target_tokens=target, ledger=ledger, roles=roles,
                               blob_store=store, tenant_id=TENANT)
    observed["floor"] = {"target": target, "result": _result_of(floor), "history": _dump(work)}
    tokens = cp.place_ledger(work, ledger, rc)
    observed["ledger"] = {"tokens": tokens, "state": ledger.to_dict(),
                          "position": next((i for i, m in enumerate(work) if lg.is_ledger(m)), None),
                          "length": len(work)}
    again = cp.place_ledger(work, ledger, rc, protect_tail_from_index=len(work) - 1)
    observed["ledger_again"] = {"tokens": again, "length": len(work)}
    attempt = cp.CompactionAttempt(tier1=t1, tier2=t2, tier3=t3, floor=floor, tokens_before=1, tokens_after=2,
                                   outcome="floor", trigger_tokens=3, target_tokens=4)
    observed["payload"] = cp.compaction_event_payload(attempt, reason="threshold")
    observed["calls"] = llm.calls
    observed["recorded"] = recorded
    observed["puts"] = store.puts
    cases.append({"case": f"tiers/{name}/{rc_name}", "kind": "tiers",
                  "input": {"history": dump_history(history) if first else None, "rc": overrides,
                            "roles": role_map_json(roles_spec, {})},
                  "observed": observed})


def lg_names(history):
    return ev.tool_names_by_call_id(history)


async def _floor_alone(cases):
    rc = rc_with(TIER_RC)
    for seed in range(4):
        name, history = compaction_transcript(seed)
        first = True
        for target in (0, 50, 10**9):
            for seeded in (False, True):
                work = list(history)
                store = ScriptedStore()
                result = await cp.run_floor(work, rc, free_target_tokens=target, compact_seeded_history=seeded,
                                            keep_recent_turns=2, blob_store=store, tenant_id="down")
                cases.append({"case": f"floor/{name}/{target}/{seeded}", "kind": "floor",
                              "input": {"history": dump_history(history) if first else None, "rc": TIER_RC,
                                        "target": target,
                                        "seeded": seeded},
                              "observed": {"result": _result_of(result), "history": _dump(work),
                                           "removable": sorted(cp.removable_indices(
                                               history, rc, keep_recent_turns=2, compact_seeded_history=seeded))}})
                first = False


def tier_cases(cases: list[dict]) -> None:
    roles_spec = {"Read": ["reads_path"], "Write": ["writes_path"], "Grep": ["searches_workspace"]}
    roles = role_map(roles_spec, {})
    for seed in range(10):
        name, history = compaction_transcript(seed)
        for rc_name, overrides in TIER_RC_VARIANTS:
            asyncio.run(_tiers(name, history, rc_name, overrides, roles, roles_spec, cases,
                               rc_name == TIER_RC_VARIANTS[0][0]))
    asyncio.run(_floor_alone(cases))
    rc = rc_with({})
    for text in ["", "one line", "a b c d e f " * 300, "\n".join(f"line {i} " + "x" * (i % 50) for i in range(300)),
                 "first\n" + "y" * 5000 + "\nlast"]:
        cases.append({"case": f"clip/{len(text)}", "kind": "clip_middle", "input": {"text": text},
                      "observed": {str(cap): cp._clip_middle(text, cap, rc) for cap in (1, 10, 50, 200, 5000)}})


# ---- seeds first: the seeded turns of earlier runs, the marks of the seed ------

from protocore.runtime import wire_format as wf  # noqa: E402

SEED = {"protocore.session_history_seed": True}
SEEDED_RC = {**TIER_RC, "compaction_seed_min_keep_turns": 1, "compaction_fold_keep_operator_turns": 0,
             "compaction_seeded_answers_protected_share": 0.02, "model_context_window": 6000}
SEEDED_KEEP = (1, 2)
SEEDED_BUDGETS = (None, 150)


def seeded_transcript(seed: int):
    """Earlier turns of a session, a seed's answer marks and masks, then this run's own work."""
    rng = random.Random(5000 + seed)
    index = 0
    history = []

    def add(role, blocks, **fields):
        nonlocal index
        history.append(msg(index, role, blocks, **fields))
        index += 1

    marked = seed % 4 != 3

    def answer_mark(value):
        return {"protocore.session_seed_answer": value} if marked else {}

    if seed % 3 == 0:
        previous = lg.Ledger()
        previous.operator = [lg.OperatorQuote("RULE: keep to the plan of the first run")]
        previous.files = {"/srv/app/old.py": "read"}
        previous.identifiers = {"10.0.0.9:80": ["host_port", 0, "bind 10.0.0.9:80"]}
        carried = lg.ledger_message(previous, rc_with({}))
        add("user", [_Text(text=carried.text)], metadata={**carried.metadata, **SEED})
    for turn in range(rng.randint(2, 5)):
        add("user", [lg_text(f"earlier question {turn}: how do I deploy /srv/app/v{turn} on port 80{turn}?")],
            metadata=dict(SEED))
        for r in range(rng.randint(0, 3)):
            call = f"s{seed}_{turn}_{r}"
            if rng.random() < 0.4:
                add("assistant", [lg_text(f"let me look at part {turn}.{r}")],
                    metadata={**SEED, **answer_mark(False)})
            add("assistant", [lg_use(call, rng.choice(["Read", "Grep"]), {"path": f"/srv/app/f{turn}{r}.py"})],
                metadata=dict(SEED))
            kind = rng.choice(["plain", "mask", "mask_error", "error", "reply"])
            if kind == "plain":
                result = lg_result(call, "\n".join(f"line {i} v={i % 5}" for i in range(rng.choice([4, 40, 160]))))
            elif kind.startswith("mask"):
                kept = ["Traceback: boom at /srv/app/x.py:3"] if kind == "mask_error" else ["the kept line 10.1.1.1:99"]
                head = wf.render_seed_mask_head("Read", 4000 + turn, error=kind == "mask_error")
                body = "\n".join([head, wf.SEED_MASK_KEPT_HEADING, *kept, wf.render_seed_mask_more(2),
                                  wf.render_seed_mask_preview_heading(20), "head of it" + "…"])
                result = lg_result(call, body, is_error=kind == "mask_error",
                                   metadata={"protocore.session_seed_mask": True} if rng.random() < 0.7 else {})
            elif kind == "error":
                result = lg_result(call, "Error: nope /srv/app/z.py\nmore", is_error=True)
            else:
                result = lg_result(call, "use 9090 please", metadata={"protocore.operator_words": True})
            add("tool", [result], metadata=dict(SEED))
        add("assistant", [lg_text(f"ANSWER {turn}: " + "words " * rng.randint(3, 120))],
            metadata={**SEED, **answer_mark(True)})
    add("user", [lg_text("Now refactor /srv/app/main.py and keep port 8080.")])
    for turn in range(rng.randint(2, 6)):
        call = f"o{seed}_{turn}"
        add("assistant", [lg_text(f"Step {turn}"), lg_use(call, "Read", {"path": f"/srv/app/m{turn}.py"})])
        add("tool", [lg_result(call, "\n".join(f"own line {i} v={i % 7}" for i in range(rng.choice([4, 60, 200]))))])
    add("assistant", [lg_text("Checking the tests now.")])
    return f"seeded{seed}", history


async def _seeds_first(name, history, keep, budget, cases, first):
    rc = rc_with(SEEDED_RC)
    roles_spec = {"Read": ["reads_path"], "Grep": ["searches_workspace"]}
    roles = role_map(roles_spec, {})
    store = ScriptedStore()
    llm = ScriptedLLM()
    work = list(history)
    observed = {}
    observed["starts"] = [i for i, m in enumerate(work) if cp._is_seeded_turn_start(m)]
    observed["operator_words"] = [i for i, m in enumerate(work) if cp._is_operator_words(m)]
    observed["text_only"] = [i for i, m in enumerate(work) if cp.is_text_only_assistant(m)]
    observed["eligible"] = [[a, b, cp._seeds_eligible(a, b)] for a in (False, True) for b in (None, 0, 1)]
    observed["protected"] = {f"{k}/{r}": sorted(cp._seed_protected_indices(
        work, compact_seeded_history=r, seeds_first_keep_turns=k))
        for k in (None, 0, 1, 2, 9) for r in (False, True)}
    observed["answers"] = {f"{k}/{b}": sorted(cp._seeded_answer_indices(work, rc, budget_tokens=b, keep_turns=k))
                           for k in (None, 1, 3) for b in (None, 0, 40, 400)}
    observed["fold_spans"] = {str(k): [list(sp) for sp in cp._fold_spans(work, len(work), rc, seeds_first_keep_turns=k)]
                              for k in (None, 0, 1, 2)}
    observed["foldable"] = {str(k): sorted(cp._foldable_indices(work, len(work), rc, seeds_first_keep_turns=k))
                            for k in (None, 1)}
    observed["floor_units"] = {f"{k}/{b}": [list(u) for u in cp._floor_units(
        work, rc, keep_recent_turns=2, protect_tail_from_index=None, compact_seeded_history=False,
        seeds_first_keep_turns=k, seeded_answers_budget_tokens=b)] for k in (None, 1, 2) for b in (None, 0, 200)}
    observed["removable"] = {f"{k}/{b}": sorted(cp.removable_indices(
        work, rc, seeds_first_keep_turns=k, seeded_answers_budget_tokens=b)) for k in (None, 1) for b in (None, 100)}
    observed["has_work"] = {str(k): {
        "tier2": cp.tier2_has_work(work, cp.CompactionState(), rc, seeds_first_keep_turns=k),
        "tier3": cp.tier3_has_work(work, rc, seeds_first_keep_turns=k),
        "floor": cp.floor_has_work(work, rc, seeds_first_keep_turns=k)} for k in (None, 0, 1, 2)}
    plan = cp._plan_tier2(list(work), cp.CompactionState(), rc, keep_recent_turns=None, protect_tail_from_index=None,
                          compact_seeded_history=False, seeds_first_keep_turns=keep,
                          seeded_answers_budget_tokens=budget, retry_failed_units=False)
    observed["plan"] = None if plan is None else {
        "synthetic": [plan.synthetic_removed, plan.synthetic_tokens_freed],
        "jobs": [[j[0].anchor_idx, list(j[0].indices), j[1], j[3], j[4]] for j in plan.jobs]}
    observed["expected"] = [cp._expected_summary_tokens("anchor", b, rc) for b in (0, 100, 1000, 100000)]
    ledger = lg.Ledger()
    state = cp.CompactionState()
    t1 = await cp.run_tier1_truncation(work, store, TENANT, rc, 200, mask_by_age=True, ledger=ledger)
    observed["tier1"] = {"result": _result_of(t1), "history": _dump(work)}
    free = max(1, cp.estimate_history_tokens(work, rc) // 3)
    t2 = await cp.run_tier2_summarisation(work, llm, state, rc, model_name="summariser", blob_store=store,
                                          tenant_id=TENANT, ledger=ledger, roles=roles, free_target_tokens=free,
                                          seeds_first_keep_turns=keep, seeded_answers_budget_tokens=budget)
    observed["tier2"] = {"free": free, "result": _result_of(t2), "history": _dump(work),
                         "state": {"summarised": sorted(state.summarised_turn_ids), "failed": state.failed_anchor_keys}}
    t3 = await cp.run_tier3_fold(work, llm, state, rc, model_name="summariser", blob_store=store,
                                 tenant_id=TENANT, ledger=ledger, roles=roles, seeds_first_keep_turns=keep)
    observed["tier3"] = {"result": _result_of(t3), "history": _dump(work)}
    target = cp.estimate_history_tokens(work, rc) // 2
    floor = await cp.run_floor(work, rc, free_target_tokens=target, ledger=ledger, roles=roles, blob_store=store,
                               tenant_id=TENANT, seeds_first_keep_turns=keep, seeded_answers_budget_tokens=budget)
    observed["floor"] = {"target": target, "result": _result_of(floor), "history": _dump(work)}
    tokens = cp.place_ledger(work, ledger, rc)
    placed = next((m for m in work if lg.is_ledger(m)), None)
    observed["ledger"] = {"tokens": tokens, "state": ledger.to_dict(),
                          "seeded": None if placed is None else bool(lg.is_seeded_message(placed)),
                          "text": None if placed is None else placed.text}
    observed["from_history"] = lg.ledger_from_history(work).to_dict()
    observed["calls"] = llm.calls
    observed["puts"] = store.puts
    cases.append({"case": f"seeds_first/{name}/{keep}/{budget}", "kind": "seeds_first",
                  "input": {"history": dump_history(history) if first else None, "rc": SEEDED_RC,
                            "roles": role_map_json(roles_spec, {}), "keep": keep, "budget": budget},
                  "observed": observed})


def seeded_ledger_cases(cases: list[dict]) -> None:
    """The ledger reading seeded messages: quotes, masks, plans, errors, files, merges, renders."""
    roles_spec = {"Read": ["reads_path"], "Plan": ["records_plan"], "Ask": ["asks_user"]}
    roles = role_map(roles_spec, {})
    for seed in range(8):
        name, history = seeded_transcript(seed)
        extra = [
            msg(200, "assistant", [lg_use("p0", "Plan", {"goal": "ship v1.0.0 from the earlier run"}),
                                   lg_use("q0", "Ask", {"question": "Which port, 8080 or 9090?"})],
                metadata=dict(SEED)),
            msg(300, "user", [lg_text("This run: deploy to 10.1.2.3:443 and keep /srv/app untouched.")]),
            msg(301, "assistant", [lg_use("p1", "Plan", {"goal": "ship v2.1.0"})]),
            msg(302, "assistant", [lg_use("p2", "Plan", {"goal": "ship v2.0.0 earlier by the clock"})],
                metadata=dict(SEED)),
        ]
        full = history + extra
        ledger = lg.Ledger()
        ledger.absorb(full, roles=roles, is_operator=cp._is_operator_words, skip=cp._is_compaction_artefact,
                      source="blob x")
        reversed_ = lg.Ledger()
        reversed_.absorb(list(reversed(full)), roles=roles, is_operator=cp._is_operator_words,
                         skip=cp._is_compaction_artefact, source="blob x")
        earlier = lg.Ledger.from_dict(ledger.to_dict())
        earlier.as_earlier_run()
        merged = lg.Ledger.from_dict(reversed_.to_dict())
        merged.merge(earlier)
        renders = {str(b): ledger.render(rc_with({}), budget_tokens=b) for b in (40, 200, 2000)}
        small = rc_with({"compaction_ledger_seeded_quote_min_tokens": 0, "compaction_ledger_seeded_quote_share": 0.5})
        message = lg.ledger_message(ledger, rc_with({}))
        cases.append({"case": f"seeded_ledger/{name}", "kind": "seeded_ledger",
                      "input": {"history": dump_history(full), "roles": role_map_json(roles_spec, {})},
                      "observed": {"state": ledger.to_dict(), "reversed": reversed_.to_dict(),
                                   "earlier": earlier.to_dict(), "merged": merged.to_dict(), "renders": renders,
                                   "small_render": ledger.render(small, budget_tokens=300),
                                   "message": None if message is None else {
                                       "text": message.text, "metadata": message.metadata},
                                   "from_history": lg.ledger_from_history(full).to_dict()}})


def seeds_first_cases(cases: list[dict]) -> None:
    for seed in range(8):
        name, history = seeded_transcript(seed)
        first = True
        for keep in SEEDED_KEEP:
            for budget in SEEDED_BUDGETS:
                asyncio.run(_seeds_first(name, history, keep, budget, cases, first))
                first = False
    seeded_ledger_cases(cases)


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--out") + 1])
    cases: list[dict] = []
    eviction_cases(cases)
    carrier_cases(cases)
    ledger_cases(cases)
    line_cap_cases(cases)
    tier_cases(cases)
    seeds_first_cases(cases)
    write_cases(out, cases)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
