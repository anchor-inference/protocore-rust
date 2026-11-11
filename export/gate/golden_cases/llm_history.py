#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the request view after a tool round, asked of the pin.

Writes ``export/gate/golden/llm_history.jsonl`` (one case per line), which
``crates/protocore/tests/ctx_llm_history.rs`` replays on a native engine:

    python export/gate/golden_cases/llm_history.py --out <file>
    python export/gate/golden_cases/llm_history.py --check

A case is an engine (``rc`` overrides, tool roles, a compaction checkpoint,
pinned results, the results a previous run trimmed) and a sequence of steps.
A step appends messages to the engine's history and builds the history the
next request is made of with the pin's ``query._llm_history``, then the
wire's pairing repair over it (``query._repair_outbound_tool_pairing``, with
the ``tool_result_pairing_repair`` placeholder): ``{"append": [message],
"view": [message], "evicted": [id], "trimmed": [id, sorted], "repaired":
[message]}``. A tool message the repair builds is stamped when it is built;
its ``created_at`` is written as ``null`` and not compared. The engine is a plain object carrying exactly the
attributes ``_llm_history`` reads, so the steps share its sticky trim set
as one run does. The checkpoint's summary message is stamped when it is
built; its ``created_at`` is written as ``null`` and not compared.
"""
from __future__ import annotations

import sys
from pathlib import Path
from types import SimpleNamespace

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/llm_history.py", "llm_history.jsonl", ["--out", "{out}"],
                           to_file=True))

sys.path.insert(0, str(Path(__file__).resolve().parent))

from _context_golden import (  # noqa: E402
    _result,
    _use,
    dump_history,
    msg,
    rc_with,
    role_map,
    role_map_json,
    write_cases,
)

from protocore.contracts.types import ImageRefBlock, TextBlock, ToolResultImage  # noqa: E402
from protocore.prompts import bundled_prompt_provider  # noqa: E402
from protocore.runtime import query  # noqa: E402
from protocore.runtime.compact_checkpoint import CompactCheckpoint  # noqa: E402
from protocore.runtime.query_engine import QueryEngineConfig  # noqa: E402

OUT = Path(__file__).resolve().parents[1] / "golden" / "llm_history.jsonl"

# Every view pass off: what the request carries is the history itself.
ALL_OFF = {"tool_result_image_keep": None}
TRIM = {
    "tool_result_stale_trim_enabled": True,
    "tool_result_fresh_count": 1,
    "tool_result_stale_max_chars": 200,
    "tool_result_stale_trim_batch_chars": 1000,
    "tool_result_stale_trim_min_share": 0.0,
}
SPLIT = {"tool_result_split_enabled": True, "tool_result_content_max_chars": 120}
ROLES = role_map_json({"Read": ["reads_path"], "Grep": ["searches_workspace"], "Write": ["writes_path"]},
                      {"path": ["path"]})
IMAGES = {"tool_result_image_keep": 2, "tool_result_image_evict_batch": 2}
EVICT = {"result_eviction_enabled": True, "result_eviction_tool_names": ["Read", "Grep"]}


def _image(n: int) -> ToolResultImage:
    return ToolResultImage(blob_ref=f"blob-img-{n}", mime_type="image/png", width=8, height=6)


def _big(tag: str, lines: int) -> str:
    return f"Source: {tag}\n" + "\n".join(f"{tag} line {i} " + "x" * 60 for i in range(lines))


class Counter:
    def __init__(self) -> None:
        self.n = 0

    def __call__(self) -> int:
        self.n += 1
        return self.n


def round_of(at: Counter, call_id: str, name: str, args: dict, content: str, **result) -> list:
    return [
        msg(at(), "assistant", [TextBlock(text=f"calling {name}"), _use(call_id, name, args)]),
        msg(at(), "tool", [_result(call_id, content, **result)]),
    ]


def cases() -> list[dict]:
    out: list[dict] = []

    def case(name: str, rc: dict, steps: list[list], *, roles=None, checkpoint=None,
             pinned=(), trimmed=()) -> None:
        out.append({
            "case": name,
            "rc": rc,
            "roles": roles,
            "checkpoint": checkpoint,
            "pinned": sorted(pinned),
            "trimmed": sorted(trimmed),
            "steps": steps,
        })

    # The second request of a run: one tool round after the user's message.
    at = Counter()
    first = [msg(at(), "user", [TextBlock(text="read a.py")]),
             *round_of(at, "c1", "Read", {"path": "a.py"}, "print(1)\n")]
    case("one_round_defaults", {}, [first])
    case("one_round_all_off", ALL_OFF, [first])

    # Stale trim: old large results are cut in one batch, and stay cut on
    # the next request after another round.
    at = Counter()
    rounds = [msg(at(), "user", [TextBlock(text="survey")])]
    for i in range(4):
        rounds += round_of(at, f"t{i}", "Read", {"path": f"f{i}.txt"}, _big(f"f{i}", 30))
    more = round_of(at, "t4", "Grep", {"pattern": "x"}, _big("g", 30))
    case("stale_trim", {**TRIM, **ALL_OFF}, [rounds, more])
    case("stale_trim_sticky_from_config", {**TRIM, **ALL_OFF}, [rounds[:5]], trimmed={"t0"})
    case("stale_trim_pinned", {**TRIM, **ALL_OFF}, [rounds, more], pinned={"t1"})

    # Split: a long result is projected to its head and a pointer.
    at = Counter()
    split = [msg(at(), "user", [TextBlock(text="fetch")]),
             *round_of(at, "s1", "Fetch", {"url": "u"}, "A" * 300, canonical_ref="blob-s1"),
             *round_of(at, "s2", "Fetch", {"url": "v"}, "é𝄞" * 200),
             *round_of(at, "s3", "Fetch", {"url": "w"}, "short")]
    case("split", {**SPLIT, **ALL_OFF}, [split])
    case("split_and_trim", {**SPLIT, **TRIM, **ALL_OFF}, [rounds, split])

    # Images: the oldest leave in whole batches; the result keeps its text.
    at = Counter()
    shots = [msg(at(), "user", [TextBlock(text="click around")])]
    for i in range(3):
        shots += round_of(at, f"i{i}", "Screen", {"step": i}, f"screen {i}",
                          images=[_image(2 * i), _image(2 * i + 1)])
    shots.append(msg(at(), "user", [ImageRefBlock(blob_ref="user-img", mime_type="image/png")]))
    more_shots = round_of(at, "i3", "Screen", {"step": 3}, "screen 3", images=[_image(6)])
    case("images", IMAGES, [shots, more_shots])
    case("images_default_keep", {}, [shots, more_shots])
    case("images_keep_zero", {"tool_result_image_keep": 0}, [shots])

    # Eviction of read-shaped results, a pinned one kept, the ids reported.
    at = Counter()
    reads = [msg(at(), "user", [TextBlock(text="look")]),
             *round_of(at, "r1", "Read", {"path": "a"}, "aaa"),
             *round_of(at, "r2", "Read", {"path": "b"}, "bbb"),
             *round_of(at, "r3", "Grep", {"pattern": "z"}, "zzz"),
             *round_of(at, "w1", "Write", {"path": "c"}, "ok")]
    case("eviction", {**EVICT, **ALL_OFF}, [reads], pinned={"r2"})
    case("eviction_by_roles", {**EVICT, "result_eviction_tool_names": [], **ALL_OFF}, [reads],
         roles=ROLES)

    # A compaction checkpoint: the summary and the retained tail.
    case("checkpoint", ALL_OFF, [reads], checkpoint=CompactCheckpoint(
        entry_id="e1", summary="earlier work", retained_from_index=3,
        file_op_facts=["read a", "wrote c"]).to_dict())

    case("trim_split_images", {**TRIM, **SPLIT, **IMAGES}, [rounds, shots[1:], split])
    # The session's next run: its user message after the earlier tool rounds.
    nxt = Counter()
    nxt.n = 100
    case("next_run", {**TRIM, **SPLIT, **IMAGES}, [
        [*rounds, *shots[1:], *split[1:], msg(nxt(), "user", [TextBlock(text="continue")])]])
    case("next_run_defaults", {}, [[*first, msg(nxt(), "user", [TextBlock(text="and b.py")])]])

    # The wire's pairing repair: an orphaned call, an orphaned result, a
    # result out of position, duplicate ids, two results in one message.
    rep = Counter()
    case("repair", ALL_OFF, [[
        msg(rep(), "user", [TextBlock(text="go")]),
        msg(rep(), "assistant", [TextBlock(text="two"), _use("p1", "Read", {"path": "a"}),
                                 _use("p2", "Read", {"path": "b"})]),
        msg(rep(), "tool", [_result("p2", "b body"), _result("p1", "a body", metadata={"keep": True})]),
        msg(rep(), "assistant", [_use("p3", "Grep", {"pattern": "x"})]),
        msg(rep(), "user", [TextBlock(text="interjection")]),
        msg(rep(), "tool", [_result("p3", "late")]),
        msg(rep(), "tool", [_result("ghost", "no call")]),
        msg(rep(), "assistant", [_use("p4", "Read", {"path": "c"}), _use("p4", "Read", {"path": "c"})]),
        msg(rep(), "assistant", [_use("p1", "Read", {"path": "a"})]),
        msg(rep(), "tool", [_result("p1", "second answer")]),
        msg(rep(), "user", [_result("p3", "again")]),
        msg(rep(), "assistant", [TextBlock(text="dangling"), _use("p5", "Write", {"path": "d"})]),
    ]])

    # Everything at once, in the pin's order.
    case("all_passes", {**EVICT, **TRIM, **SPLIT, **IMAGES}, [rounds, split, shots[1:], more],
         roles=ROLES,
         checkpoint=CompactCheckpoint(entry_id="e2", summary="s", retained_from_index=1).to_dict(),
         pinned={"t2"})
    return out


def run(spec: dict) -> dict:
    roles = spec["roles"]
    config = QueryEngineConfig(
        run_id="r", tenant_id="t", session_id="s", model_name="m",
        rc=rc_with(spec["rc"]),
        **({"tool_roles": role_map(roles["roles"], roles["aliases"])} if roles else {}),
    )
    checkpoint = spec["checkpoint"]
    engine = SimpleNamespace(
        history=[],
        config=config,
        prompt_provider=bundled_prompt_provider(),
        compact_checkpoint=CompactCheckpoint.from_dict(checkpoint) if checkpoint else None,
        _pinned_tool_result_ids=set(spec["pinned"]),
        _trimmed_tool_result_ids=frozenset(spec["trimmed"]),
    )
    steps = []
    for append in spec["steps"]:
        engine.history = [*engine.history, *append]
        view, evicted = query._llm_history(engine)
        dumped = dump_history(view)
        if engine.compact_checkpoint is not None:
            dumped[0]["created_at"] = None
        placeholder = engine.prompt_provider.render("tool_result_pairing_repair", {})
        repaired = query._repair_outbound_tool_pairing(view, placeholder=placeholder)
        built = {id(message) for message in view}
        repaired_dump = dump_history(repaired)
        for message, dumped_message in zip(repaired, repaired_dump, strict=True):
            if (id(message) not in built and message.role.value == "tool") or (
                    engine.compact_checkpoint is not None and message is view[0]):
                dumped_message["created_at"] = None
        steps.append({
            "append": dump_history(append),
            "view": dumped,
            "evicted": evicted,
            "trimmed": sorted(engine._trimmed_tool_result_ids),
            "repaired": repaired_dump,
        })
    return {**spec, "steps": steps}


def main() -> None:
    out = OUT
    if "--out" in sys.argv:
        out = Path(sys.argv[sys.argv.index("--out") + 1])
    write_cases(out, [run(spec) for spec in cases()])


if __name__ == "__main__":
    main()
