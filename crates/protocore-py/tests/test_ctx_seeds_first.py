# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Seeds-first compaction against the pin.

``test_ctx_seeds_first_probe.py`` asks the same questions of the pinned
checkout, on the reference interpreter, and of the wheel: the mask lines of a
session seed and their parser, the ledger over seeded and own messages, the
selectors of seeded turns, and whole manager passes over seeded histories
(routine and reactive, the setting on and off, a prompt count above the
estimate). Every answer must be the pin's. Then what the facade exports, and
the batches of a pass counted with a summariser that really takes time (the
upstream node that counts them with ``sleep(0)`` reads the loop's scheduling
of the host's tasks, which the native pass does not reproduce task for task).
"""
from __future__ import annotations

import asyncio
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_ctx_seeds_first_probe.py")
ROOT = Path(__file__).resolve().parents[3]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _reference_python() -> str:
    """The reference interpreter of the wheel's own Python version (`pin_compare.reference_python`)."""
    from pin_compare import reference_python

    return reference_python()


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert sorted(wheel) == sorted(pin)
    for case in pin:
        assert wheel[case] == pin[case], case


def test_the_cases_exercise_seeds_first(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    # The mask parser: a mask, a mask that reported an error, no mask.
    assert pin["mask_parse[full]"][1:] == [True, 4096]
    assert pin["mask_parse[none]"] is None
    assert pin["mask_parse[wide]"][2] == 4096
    # The ledger keeps an earlier run's words apart from this run's, and an
    # earlier run's plan behind this run's.
    assert [q["seeded"] for q in pin["ledger_fields"]["operator"]] == [True, True, False]
    assert pin["ledger_fields"]["earlier_open"] == []
    assert pin["ledger_fields"]["open_items"] == ["plan (Plan) — goal: ship 2.0.0"]
    assert pin["ledger_earlier"]["earlier_open"] == ["plan (Plan) — goal: ship 2.0.0"]
    assert pin["ledger_only_seeded"] == [True, False]
    # The selectors: the newest seeded turn is kept whole, answers are marked.
    assert pin["selectors"]["protected"]["1"] == [12, 13, 14, 15]
    assert pin["selectors"]["answers"]["300"] == [11]
    # The passes: summarising and the floor take seeded spans when the setting
    # is on and leave them when it is off.
    outcomes = {name: case["attempt"] for name, case in pin.items() if name.startswith("pass[wide") and "attempt" in case}
    assert any(a["tier2"] and a["tier2"][0] for a in outcomes.values())
    assert any(a["floor"] and a["floor"][0] for a in outcomes.values())
    on, off = pin["pass[routine/500]"], pin["pass[off]"]
    assert on["seeded_left"] < off["seeded_left"]
    assert pin["pass[measured_off/9000]"]["attempt"]["target"] == pin["pass[off]"]["attempt"]["target"]
    assert pin["pass[measured/9000]"]["attempt"]["target"] != pin["pass[off]"]["attempt"]["target"]


def test_the_facade_exports_the_extensions_names() -> None:
    import dataclasses

    from protocore.runtime import wire_format
    from protocore.runtime.context import compaction, ledger

    for module, names in (
        (compaction, ("_is_operator_words", "_is_seeded_turn_start", "_seed_protected_indices",
                      "_seeded_answer_indices", "_seeds_eligible", "_expected_summary_tokens",
                      "is_text_only_assistant")),
        (ledger, ("is_seeded_message", "RANK_EARLIER", "_fit_quotes", "_merge_items", "_holds_plan",
                  "_omission_line", "_own_quote_lines", "_earlier_quote_lines", "_masked_reply_cut_note")),
        (wire_format, ("parse_seed_mask", "render_seed_mask_head", "render_seed_mask_more",
                       "render_seed_mask_preview_heading", "SEED_MASK_KEPT_HEADING", "_SEED_MASK_HEAD_RE")),
    ):
        native = sys.modules["protocore._rs." + module.__name__.removeprefix("protocore.")]
        for name in names:
            assert getattr(module, name) is getattr(native, name), name
    assert dataclasses.is_dataclass(wire_format.SeedMask)
    assert [f.name for f in dataclasses.fields(wire_format.SeedMask)] == ["lines", "reported_error", "characters"]
    from protocore.contracts.types import SESSION_SEED_ANSWER_METADATA_KEY, SESSION_SEED_MASK_METADATA_KEY

    assert SESSION_SEED_ANSWER_METADATA_KEY == "protocore.session_seed_answer"
    assert SESSION_SEED_MASK_METADATA_KEY == "protocore.session_seed_mask"


def test_the_two_new_constants_of_the_pin_are_loop_constants() -> None:
    from protocore.contracts.runtime_constants import LoopConstants

    rc = LoopConstants()
    assert rc.compaction_seeded_turns_first_enabled is True
    assert rc.compaction_seed_min_keep_turns == 1
    assert rc.compaction_seeded_answers_protected_share == 0.25
    assert rc.compaction_seeded_target_margin_ratio == 0.05
    assert rc.compaction_ledger_seeded_quote_share == 0.25
    assert rc.compaction_ledger_seeded_quote_min_tokens == 1000


@pytest.mark.asyncio
async def test_a_pass_owed_several_small_seeded_units_does_not_send_them_in_extra_rounds() -> None:
    """The upstream node of the same name, with a summariser that waits for real.

    The pass is owed a few hundred tokens; seeded units whose summaries free
    nothing are batched with the ones that do, so the calls go out in the
    batches the pin sends, not one call at a time.
    """
    from protocore.contracts.llm import LLMRequest, LLMResponse
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import (
        SESSION_HISTORY_SEED_METADATA_KEY,
        Message,
        MessageRole,
        TextBlock,
        ToolResultBlock,
        ToolUseBlock,
    )
    from protocore.runtime.context.compaction import CompactionState
    from protocore.runtime.context.manager import ContextManager
    from protocore.tests_support.adapters import InMemoryBlobStore, InMemoryLLMProvider

    class Rounds(InMemoryLLMProvider):
        def __init__(self) -> None:
            super().__init__()
            self.in_flight = 0
            self.rounds = 0
            self.calls = 0

        async def complete_text(self, request: LLMRequest) -> LLMResponse:
            if self.in_flight == 0:
                self.rounds += 1
            self.in_flight += 1
            self.calls += 1
            try:
                await asyncio.sleep(0.03)
                self.queue_response(text="## Progress\ncondensed")
                return await super().complete_text(request)
            finally:
                self.in_flight -= 1

    seed = {SESSION_HISTORY_SEED_METADATA_KEY: True}

    def msg(role: str, blocks: list, seeded: bool) -> Message:
        return Message(role=MessageRole(role), content_blocks=blocks, metadata=dict(seed if seeded else {}))

    history: list[Message] = []
    for n in range(12):
        history += [
            msg("user", [TextBlock(text=f"SEEDMARK-{n} question")], True),
            msg("assistant", [ToolUseBlock(tool_call_id=f"s{n}", name="lookup", arguments_json="{}")], True),
            msg("tool", [ToolResultBlock(tool_call_id=f"s{n}", content=f"SEEDMARK-{n} detail line with words. " * 90)], True),
            msg("assistant", [TextBlock(text=f"SEEDMARK-{n} answer")], True),
        ]
    history.append(msg("user", [TextBlock(text="THE TASK")], False))
    for n in range(2):
        history += [
            msg("assistant", [ToolUseBlock(tool_call_id=f"o{n}", name="lookup", arguments_json="{}")], False),
            msg("tool", [ToolResultBlock(tool_call_id=f"o{n}", content=f"OWNMARK-{n} line of output. " * 300)], False),
        ]
    rc = LoopConstants(model_context_window=8_000, compaction_keep_recent_turns=2, compaction_summariser_parallelism=4)
    llm = Rounds()
    manager = ContextManager(rc=rc, blob_store=InMemoryBlobStore(), compaction_llm=llm)
    attempt = await manager.run_compaction(
        history=history, compaction_state=CompactionState(), tenant_id="t", model_name="m", overhead_tokens=1_000
    )
    assert attempt.tier2 is not None and llm.calls >= 5
    assert llm.rounds <= -(-llm.calls // 4) + 1, (llm.calls, llm.rounds)
