# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_ctx_seeds_first.py`` asks of seeds-first compaction.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. The cases are the
session seed's mask lines and their parser, the ledger over seeded and own
messages (what a field holds, how a container read off it changes the ledger,
equality, merging, rendering), and whole manager passes over seeded histories:
routine and reactive, with the setting on and off, a prompt count that reads
higher than the estimate, a summariser that is a function of its request.
Collected by pytest it asks nothing.
"""
from __future__ import annotations

import asyncio
import copy
import json
import pickle
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def _cases() -> dict[str, Any]:
    from protocore.contracts.llm import LLMRequest, LLMResponse
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.tool_roles import ToolRole, ToolRoleMap
    from protocore.contracts.types import (
        SESSION_HISTORY_SEED_METADATA_KEY,
        Message,
        MessageRole,
        TextBlock,
        ToolResultBlock,
        ToolUseBlock,
    )
    from protocore.runtime import wire_format as wf
    from protocore.runtime.context import compaction as cp
    from protocore.runtime.context import ledger as lg
    from protocore.runtime.context.compaction import CompactionState
    from protocore.runtime.context.manager import ContextManager
    from protocore.tests_support.adapters import InMemoryBlobStore, InMemoryLLMProvider

    out: dict[str, Any] = {}
    seed = {SESSION_HISTORY_SEED_METADATA_KEY: True}
    answer_key = "protocore.session_seed_answer"
    mask_key = "protocore.session_seed_mask"

    def dump(history: list[Message]) -> list[Any]:
        return [m.model_dump(mode="json", exclude={"created_at"}) for m in history]

    def error(exc: BaseException) -> dict[str, Any]:
        return {"raised": type(exc).__name__, "text": str(exc)}

    # ---- the mask lines and their parser ------------------------------------
    head = wf.render_seed_mask_head("Read", 4096, error=True)
    body = "\n".join(
        [head, wf.SEED_MASK_KEPT_HEADING, "kept one", wf.render_seed_mask_more(3),
         wf.render_seed_mask_preview_heading(12), "the head…"]
    )
    out["mask_render"] = [head, wf.render_seed_mask_head("Bash(ls)", 0, error=False),
                          wf.render_seed_mask_more(7), wf.render_seed_mask_preview_heading(40)]
    for name, text in {"full": body, "plain": wf.render_seed_mask_head("X", 5, error=False), "none": "hello",
                       "padded": "\n  " + body + "\n", "wide": head.replace("4096", "٤٠٩٦")}.items():
        mask = wf.parse_seed_mask(text)
        out[f"mask_parse[{name}]"] = None if mask is None else [list(mask.lines), mask.reported_error, mask.characters]
    out["mask_patterns"] = [wf._SEED_MASK_HEAD_RE.pattern, wf._SEED_MASK_MORE_RE.pattern,
                            wf._SEED_MASK_PREVIEW_RE.pattern]

    # ---- the ledger ---------------------------------------------------------
    roles = ToolRoleMap.declare({"Read": [ToolRole("reads_path")], "Plan": [ToolRole("records_plan")]})

    from datetime import UTC, datetime, timedelta

    clock = [0]

    def msg(role: str, blocks: list[Any], seeded: bool = False, **meta: Any) -> Message:
        metadata = {**(seed if seeded else {}), **meta}
        clock[0] += 1
        return Message(role=MessageRole(role), content_blocks=blocks, metadata=metadata,
                       created_at=datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC) + timedelta(seconds=clock[0]))

    def seeded_history() -> list[Message]:
        masked = "\n".join([head, wf.SEED_MASK_KEPT_HEADING, "Traceback at /srv/app/x.py:3", wf.render_seed_mask_more(2)])
        return [
            msg("user", [TextBlock(text="RULE: never touch /srv/prod on port 8443")], True),
            msg("assistant", [ToolUseBlock(tool_call_id="a", name="Read", arguments_json='{"path": "/srv/app/x.py"}')], True),
            msg("tool", [ToolResultBlock(tool_call_id="a", content=masked, metadata={mask_key: True})], True),
            msg("tool", [ToolResultBlock(tool_call_id="b", content=body, metadata={mask_key: False})], True),
            msg("tool", [ToolResultBlock(tool_call_id="c", content=body,
                                         metadata={"protocore.operator_words": True, mask_key: True})], True),
            msg("assistant", [ToolUseBlock(tool_call_id="p", name="Plan", arguments_json='{"goal": "ship 1.0.0"}')], True),
            msg("user", [TextBlock(text="This run: deploy to 10.1.2.3:443")]),
            msg("tool", [ToolResultBlock(tool_call_id="d", content=body)]),
            msg("assistant", [ToolUseBlock(tool_call_id="q", name="Plan", arguments_json='{"goal": "ship 2.0.0"}')]),
        ]

    ledger = lg.Ledger()
    ledger.absorb(seeded_history(), roles=roles, is_operator=cp._is_operator_words,
                  skip=cp._is_compaction_artefact, source="blob s")
    out["ledger_state"] = ledger.to_dict()
    out["ledger_fields"] = {name: getattr(ledger, name) for name in (
        "operator_dropped", "seeded_dropped", "files_seeded", "errors_seeded", "plan_at", "earlier_plan_at",
        "own_content", "compacted_messages", "operator", "files", "identifiers", "errors", "open_items",
        "earlier_open")}
    out["ledger_fields"]["operator"] = [q.to_dict() for q in ledger.operator]
    out["ledger_render"] = {str(b): ledger.render(LoopConstants(), budget_tokens=b) for b in (60, 400, 4000)}
    out["ledger_message"] = (lambda m: None if m is None else [m.text, m.metadata])(
        lg.ledger_message(ledger, LoopConstants()))
    earlier = lg.Ledger.from_dict(ledger.to_dict())
    earlier.as_earlier_run()
    out["ledger_earlier"] = earlier.to_dict()
    merged = lg.Ledger()
    merged.merge(earlier)
    merged.merge(ledger)
    out["ledger_merged"] = merged.to_dict()
    only_seeded = lg.Ledger()
    only_seeded.absorb(seeded_history()[:6], roles=roles, is_operator=cp._is_operator_words,
                       skip=cp._is_compaction_artefact)
    carried = lg.ledger_message(only_seeded, LoopConstants())
    out["ledger_only_seeded"] = [carried.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY), only_seeded.own_content]
    out["is_seeded_message"] = [lg.is_seeded_message(m) for m in seeded_history()]
    out["ledger_from_history"] = lg.ledger_from_history([carried, *seeded_history()[6:]]).to_dict()
    out["constants"] = [lg._MAX_SEEDED_OPERATOR, lg._MAX_SEEDED_OPERATOR_CHARS, lg._PLAN_PREFIX,
                        lg._EARLIER_ITEM_LABEL, lg._EARLIER_WHAT, lg.RANK_EARLIER]
    out["helpers"] = {
        "holds_plan": [lg._holds_plan(["plan (X) — a"]), lg._holds_plan(["asked the operator: q"]), lg._holds_plan([])],
        "merge_items": [list(lg._merge_items(["plan (A) — 1"], 5.0, ["plan (B) — 2"], 3.0)),
                        list(lg._merge_items(["plan (A) — 1"], 5.0, ["plan (B) — 2"], 8.0)),
                        list(lg._merge_items(["q1"], 1.0, ["q2", "q1"], 2.0))],
        "cut_note": lg._masked_reply_cut_note(12),
        "omission": lg._omission_line([lg.OperatorQuote("a", "blob 1"), lg.OperatorQuote("b")], 2, what="things"),
    }

    # a container read off the ledger writes its changes back to it
    live = lg.Ledger()
    live.files["/a"] = "read"
    live.errors.append("tool: boom")
    live.open_items.append("asked the operator: x?")
    live.identifiers["id"] = ["id", 1, "ctx"]
    live.operator.append(lg.OperatorQuote("said it"))
    out["ledger_views"] = live.to_dict()
    live2 = lg.Ledger(files={"/a": "read"}, errors=["x"], errors_seeded=1, files_seeded=1)
    live2.files.pop("/a")
    out["ledger_views_pop"] = [live2.to_dict()["files"], live2.to_dict()["files_seeded"], live2.errors_seeded]
    out["ledger_copies"] = [
        type(copy.copy(live.files)).__name__, type(copy.deepcopy(live.errors)).__name__,
        type(pickle.loads(pickle.dumps(live.files))).__name__, type(live.files.copy()).__name__,
        live == lg.Ledger.from_dict(live.to_dict()), repr(lg.OperatorQuote("t", "s", "l", True)),
        lg.OperatorQuote("t") == lg.OperatorQuote("t", seeded=False), lg.OperatorQuote("t", seeded=True).seeded,
    ]
    old_fields = lg.Ledger.from_dict({"operator": ["bare text"], "files": {"/p": "read"}, "errors": ["e"]})
    out["ledger_old_state"] = old_fields.to_dict()
    clamp = lg.Ledger.from_dict({"files": {"/p": "read"}, "files_seeded": 9, "errors": ["e"], "errors_seeded": -3})
    out["ledger_clamped"] = [clamp.files_seeded, clamp.errors_seeded]
    try:
        lg.Ledger().files_seeded = 1
        out["ledger_assign"] = "assigned"
    except Exception as exc:  # noqa: BLE001
        out["ledger_assign"] = error(exc)

    # ---- the selectors and a whole pass --------------------------------------
    def rc_of(**kw: Any) -> LoopConstants:
        return LoopConstants(model_context_window=8_000, compaction_keep_recent_turns=2, **kw)

    def words(mark: str, n: int) -> str:
        return " ".join(f"{mark}{i}" for i in range(n))

    def turn(n: int, size: int, answer_mark: bool | None) -> list[Message]:
        meta = {} if answer_mark is None else {answer_key: answer_mark}
        return [
            msg("user", [TextBlock(text=f"earlier question {n}")], True),
            msg("assistant", [ToolUseBlock(tool_call_id=f"s{n}", name="Read", arguments_json='{"path": "/f%d"}' % n)], True),
            msg("tool", [ToolResultBlock(tool_call_id=f"s{n}", content=words(f"r{n}_", size))], True),
            msg("assistant", [TextBlock(text=f"ANSWER {n} {words('w', size // 4)}")], True, **meta),
        ]

    def own(rounds: int, size: int) -> list[Message]:
        history = [msg("user", [TextBlock(text="THE TASK")])]
        for n in range(rounds):
            history += [
                msg("assistant", [ToolUseBlock(tool_call_id=f"o{n}", name="Read", arguments_json='{"path": "/o%d"}' % n)]),
                msg("tool", [ToolResultBlock(tool_call_id=f"o{n}", content=words(f"o{n}_", size))]),
            ]
        return history

    def build(turns: int, own_rounds: int, marks: bool | None = True) -> list[Message]:
        history: list[Message] = []
        for n in range(turns):
            history += turn(n, 700, True if marks else None)
        return history + own(own_rounds, 900)

    base_history = build(4, 3)
    out["selectors"] = {
        "starts": [cp._is_seeded_turn_start(m) for m in base_history],
        "words": [cp._is_operator_words(m) for m in base_history],
        "text_only": [cp.is_text_only_assistant(m) for m in base_history],
        "protected": {f"{k}": sorted(cp._seed_protected_indices(base_history, compact_seeded_history=False,
                                                               seeds_first_keep_turns=k)) for k in (None, 0, 1, 2)},
        "answers": {f"{b}": sorted(cp._seeded_answer_indices(base_history, rc_of(), budget_tokens=b, keep_turns=1))
                    for b in (None, 0, 300)},
        "marks_off": sorted(cp._seeded_answer_indices(build(4, 3, None), rc_of(), keep_turns=1)),
        "eligible": [cp._seeds_eligible(a, b) for a in (False, True) for b in (None, 0, 1)],
        "expected": [cp._expected_summary_tokens("k", n, rc_of()) for n in (0, 500, 50_000)],
    }

    class Summariser(InMemoryLLMProvider):
        async def complete_text(self, request: LLMRequest) -> LLMResponse:
            self.queue_response(text=f"## Progress\ncondensed {len(request.messages[-1].text) % 97}")
            return await super().complete_text(request)

    def manager(rc: LoopConstants, with_llm: bool) -> ContextManager:
        return ContextManager(rc=rc, blob_store=InMemoryBlobStore(),
                              compaction_llm=Summariser() if with_llm else None)

    def shape(history: list[Message]) -> list[Any]:
        return [[m.role.value, bool(m.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY)),
                 cp._is_compaction_summary(m), lg.is_ledger(m), len(m.text) // 50] for m in history]

    def attempt_json(attempt: Any) -> dict[str, Any]:
        return {
            "fixed": attempt.fixed_tokens, "target": attempt.target_tokens, "before": attempt.prompt_before,
            "after": attempt.prompt_after, "outcome": attempt.outcome, "ledger": attempt.ledger_tokens,
            "tier1": None if attempt.tier1 is None else [attempt.tier1.tokens_freed, attempt.tier1.messages_modified],
            "tier2": None if attempt.tier2 is None else [attempt.tier2.turns_summarised, attempt.tier2.tokens_freed],
            "tier3": None if attempt.tier3 is None else [attempt.tier3.spans_folded, attempt.tier3.tokens_freed],
            "floor": None if attempt.floor is None else [attempt.floor.messages_dropped, attempt.floor.tokens_freed],
        }

    def run_pass(name: str, history: list[Message], rc: LoopConstants, *, with_llm: bool = True,
                 reactive: bool = False, measured: int | None = None, overhead: int = 1_500, forced: bool = False) -> None:
        work = [m.model_copy() for m in history]
        mgr = manager(rc, with_llm)
        kwargs: dict[str, Any] = {}
        if measured is not None:
            kwargs["measured_prompt_tokens"] = measured
        try:
            if forced or reactive:
                call = mgr.force_compaction(
                    history=work, compaction_state=CompactionState(), tenant_id="t", model_name="m",
                    reactive=reactive, llm_tiers=with_llm, overhead_tokens=overhead, **kwargs)
            else:
                call = mgr.run_compaction(
                    history=work, compaction_state=CompactionState(), tenant_id="t", model_name="m",
                    llm_tiers=with_llm, overhead_tokens=overhead, **kwargs)
            attempt = asyncio.run(call)
            out[f"pass[{name}]"] = {"attempt": attempt_json(attempt), "history": shape(work),
                                    "seeded_left": sum(1 for m in work if m.metadata.get(SESSION_HISTORY_SEED_METADATA_KEY))}
        except Exception as exc:  # noqa: BLE001 - the class and the text are the answer
            out[f"pass[{name}]"] = {"raised": error(exc)}

    tight = rc_of()
    big = build(7, 4)
    for overhead in (500, 1_500, 3_500):
        run_pass(f"routine/{overhead}", big, tight, overhead=overhead)
        run_pass(f"routine_nollm/{overhead}", big, tight, with_llm=False, overhead=overhead)
    run_pass("off", big, rc_of(compaction_seeded_turns_first_enabled=False))
    run_pass("keep0", big, rc_of(compaction_seed_min_keep_turns=0))
    run_pass("keep3", big, rc_of(compaction_seed_min_keep_turns=3))
    run_pass("no_answers", big, rc_of(compaction_seeded_answers_protected_share=0.0))
    run_pass("all_answers", big, rc_of(compaction_seeded_answers_protected_share=1.0))
    run_pass("margin0", big, rc_of(compaction_seeded_target_margin_ratio=0.0))
    run_pass("margin20", big, rc_of(compaction_seeded_target_margin_ratio=0.2))
    run_pass("unmarked", build(7, 4, None), tight)
    run_pass("reactive", big, tight, reactive=True)
    run_pass("forced", big, tight, forced=True)
    run_pass("own_only", own(6, 1_400), tight)
    run_pass("seeded_only", build(7, 0), tight)
    for measured in (0, 4_000, 9_000, 14_000):
        run_pass(f"measured/{measured}", big, tight, measured=measured)
        run_pass(f"measured_nollm/{measured}", big, tight, with_llm=False, measured=measured)
        run_pass(f"measured_off/{measured}", big, rc_of(compaction_seeded_turns_first_enabled=False), measured=measured)

    # No masking (every result is recent), so the summarising tiers and the
    # floor do the work: over windows where the seeded turns hold the prompt
    # over the trigger, and where they do not.
    for window in (9_000, 14_000, 22_000):
        for keep, answers_share in ((1, 0.25), (0, 0.0), (2, 1.0)):
            rc = LoopConstants(model_context_window=window, compaction_keep_recent_turns=2,
                               compaction_mask_keep_recent_results=1_000, compaction_seed_min_keep_turns=keep,
                               compaction_seeded_answers_protected_share=answers_share)
            for overhead in (400, 2_500):
                for flavour, kwargs in {"llm": {}, "nollm": {"with_llm": False}, "forced": {"forced": True},
                                        "reactive": {"reactive": True}}.items():
                    run_pass(f"wide/{window}/{keep}/{overhead}/{flavour}", big, rc, overhead=overhead, **kwargs)
            run_pass(f"wide_measured/{window}/{keep}", big, rc, measured=window)
    off = LoopConstants(model_context_window=14_000, compaction_keep_recent_turns=2,
                        compaction_mask_keep_recent_results=1_000, compaction_seeded_turns_first_enabled=False)
    run_pass("wide_off", big, off, overhead=400)

    for name, flags in {"routine": {}, "reactive": {"reactive": True}}.items():
        work = [m.model_copy() for m in big]
        mgr = manager(tight, True)
        out[f"proactive[{name}]"] = mgr.has_proactive_work(work, CompactionState(), force=False,
                                                           protect_tail_from_index=None, llm_tiers=True)
    return out


if __name__ == "__main__":
    json.dump(_cases(), sys.stdout, ensure_ascii=False, sort_keys=True, default=str)
