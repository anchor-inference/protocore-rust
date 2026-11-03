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


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--out") + 1])
    cases: list[dict] = []
    eviction_cases(cases)
    carrier_cases(cases)
    ledger_cases(cases)
    line_cap_cases(cases)
    write_cases(out, cases)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
