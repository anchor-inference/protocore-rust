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
    dump_history,
    random_transcript,
    role_map,
    role_map_json,
    rc_with,
    scenario_transcripts,
    write_cases,
)

from protocore.prompts import bundled_prompt_provider  # noqa: E402
from protocore.runtime import result_eviction as ev  # noqa: E402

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


def main() -> int:
    out = OUT
    if "--out" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--out") + 1])
    cases: list[dict] = []
    eviction_cases(cases)
    line_cap_cases(cases)
    write_cases(out, cases)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
