#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of LoopConstants, its budgets and the token estimate, answered by the pin.

Run with the reference environment's interpreter and the pinned checkout first
on ``sys.path``; prints one JSON object per line, which
``export/gate/golden/runtime_constants.jsonl`` holds and
``crates/protocore/tests/golden_runtime_constants.rs`` replays on the crate:

    PYTHONDONTWRITEBYTECODE=1 target/gate/venv-reference/bin/python -P \\
        export/gate/golden_cases/runtime_constants.py <pinned tree> \\
        > export/gate/golden/runtime_constants.jsonl

Cases: the defaults; documents that are accepted (lax coercion) with what
they read as; documents that are refused with Pydantic's errors (location,
type, message); ``long_run()``; ``derive_budgets`` over several windows and
tunings; ``estimate_tokens_python`` over a mixed corpus and tunings.
"""
from __future__ import annotations

import json
import sys

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    # Ask the pin again and compare with the file in the tree (the gate runs this).
    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/runtime_constants.py", "runtime_constants.jsonl", ["{tree}"]))

sys.path.insert(0, sys.argv[1])

from pydantic import ValidationError  # noqa: E402

from protocore.contracts.runtime_constants import LONG_RUN_LOOP_GUARD, LoopConstants  # noqa: E402
from protocore.runtime.context.budgets import derive_budgets  # noqa: E402
from protocore.runtime.token_counting import estimate_tokens_python  # noqa: E402

ACCEPTED = [
    {},
    {"model_context_window": "4096", "request_context_safety_tokens": 10},
    {"model_context_window": 8192.0},
    {"compaction_trigger_ratio": "0.5"},
    {"compaction_trigger_ratio": 0.5, "compaction_emergency_ratio": 1},
    {"loop_guard_enabled": 1},
    {"loop_guard_enabled": "yes"},
    {"loop_guard_enabled": "off"},
    {"compaction_tracked_tool_names": ["Read"]},
    {"compaction_tracked_tool_names": []},
    {"recovery_budget_max_attempts": None},
    {"recovery_budget_max_attempts": 3},
    {"tool_result_image_keep": None},
    {"memory_default_scope": "agent"},
    {"steer_default_mode": "all"},
    {"tool_result_truncation_ratio": 0.5},
    {"model_context_window": "1_000", "request_context_safety_tokens": 10},
    {"compaction_emergency_ratio": True},
    {"session_seed_fold_target_ratio": 0.0, "session_seed_fold_trigger_ratio": 0.01},
    {"session_memory_running_summary_token_cap": 500, "session_memory_fold_max_output_tokens": 500},
    {"session_memory_running_summary_token_cap": 0, "session_memory_fold_max_output_tokens": 50_000},
]

REFUSED = [
    {"model_context_window": 0},
    {"model_context_window": -5},
    {"model_context_window": "abc"},
    {"model_context_window": 1.5},
    {"model_context_window": None},
    {"compaction_trigger_ratio": 0.0},
    {"compaction_trigger_ratio": 1.5},
    {"compaction_trigger_ratio": "x"},
    {"tool_result_truncation_ratio": 0.51},
    {"longfile_plateau_min_mutations": 0},
    {"tool_dispatch_consecutive_error_cap": 1},
    {"recovery_budget_max_attempts": -1},
    {"execution_profile_plan_tools": ""},
    {"tool_deferral_mode": "sometimes"},
    {"memory_default_scope": "planet"},
    {"loop_guard_enabled": "maybe"},
    {"loop_guard_enabled": 2},
    {"compaction_tracked_tool_names": "Read"},
    {"compaction_tracked_tool_names": ["Read", 3]},
    {"compaction_mask_keep_reads_pattern": 5},
    {"kb_max_wiki_bytes": 1},
    {"model_context_window": 0, "compaction_trigger_ratio": 2.0},
    {"compaction_trigger_ratio": 0.95, "compaction_emergency_ratio": 0.9},
    {"request_context_safety_tokens": 49152},
    {"compaction_ledger_min_tokens": 7000},
    {"llm_output_max_tokens_ratio": 0.95},
    {"system_prompt_max_ratio": 0.6, "skill_index_budget_ratio": 0.5},
    {"llm_stream_stall_threshold_seconds": 90.0},
    {"llm_stream_reasoning_idle_timeout_seconds": 89.0},
    {"resilience_backoff_base_seconds": 5.0, "resilience_backoff_max_seconds": 1.0},
    {"session_seed_fold_target_ratio": 0.7, "session_seed_fold_trigger_ratio": 0.7},
    {"session_seed_fold_target_ratio": 0.95, "session_seed_fold_trigger_ratio": 0.9},
    {"session_memory_running_summary_token_cap": 500, "session_memory_fold_max_output_tokens": 501},
    # Several rules broken at once: the first in the validator's order answers.
    {
        "session_seed_fold_target_ratio": 0.7,
        "session_seed_fold_trigger_ratio": 0.7,
        "session_memory_running_summary_token_cap": 500,
        "session_memory_fold_max_output_tokens": 501,
        "compaction_ledger_min_tokens": 7000,
    },
    {
        "session_memory_running_summary_token_cap": 500,
        "session_memory_fold_max_output_tokens": 501,
        "compaction_ledger_min_tokens": 7000,
    },
    {
        "compaction_trigger_ratio": 0.95,
        "compaction_emergency_ratio": 0.9,
        "session_seed_fold_target_ratio": 0.7,
        "session_seed_fold_trigger_ratio": 0.7,
    },
]

BUDGETS = [
    {},
    {"model_context_window": 32_768},
    {"model_context_window": 200_000},
    {"model_context_window": 1_000_000, "compaction_trigger_ratio": 0.9},
    {"provider_reserves_output_in_context_window": False},
    {"model_context_window": 4096, "request_context_safety_tokens": 10},
    {"model_context_window": 600, "request_context_safety_tokens": 500},
]

CORPUS = [
    "",
    "a",
    "hello world",
    "Привет, мир",
    "日本語のテキストです",
    '{"key": ["value", 1, null], "other": {"nested": true}}',
    r'{"text": "\u0440\u0443\u0441"}',
    r"\u04z9 Ԁ \u04 \\u0430",
    "Mixed Привет 日本語 {\"k\": 1} and \\u0435 all at once",
    "emoji \U0001f600",
    "\u0301combinin\u0301g",
    "a" * 1001,
    "я" * 999,
]

RATIOS = [
    (4.0, 2.5, 1.2, 1.5, 3.5),
    (3.3, 2.1, 1.7, 1.1, 2.9),
    (1.0, 7.5, 0.25, 9.0, 0.5),
]


def errors_of(exc: ValidationError) -> list[dict]:
    return [
        {"loc": [str(part) for part in error["loc"]], "type": error["type"], "msg": error["msg"]}
        for error in exc.errors(include_url=False)
    ]


def emit(case: dict) -> None:
    print(json.dumps(case, ensure_ascii=False, sort_keys=False))


def main() -> None:
    emit({"case": "defaults", "document": LoopConstants().model_dump(mode="json")})
    emit({"case": "long_run_loop_guard", "preset": LONG_RUN_LOOP_GUARD})
    emit({"case": "long_run", "overrides": {}, "document": LoopConstants.long_run().model_dump(mode="json")})
    emit({
        "case": "long_run",
        "overrides": {"model_context_window": 200_000, "loop_guard_nudge_max": 5},
        "document": LoopConstants.long_run(model_context_window=200_000, loop_guard_nudge_max=5).model_dump(mode="json"),
    })
    for document in ACCEPTED:
        emit({"case": "accepted", "input": document, "document": LoopConstants.model_validate(document).model_dump(mode="json")})
    for document in REFUSED:
        try:
            LoopConstants.model_validate(document)
        except ValidationError as exc:
            emit({"case": "refused", "input": document, "errors": errors_of(exc)})
        else:
            raise SystemExit(f"accepted, expected refused: {document}")
    for document in BUDGETS:
        budgets = derive_budgets(LoopConstants.model_validate(document))
        emit({"case": "budgets", "input": document, "budgets": {
            name: getattr(budgets, name) for name in budgets.__dataclass_fields__
        } | {"fixed_overhead_tokens": budgets.fixed_overhead_tokens}})
    names = (
        "token_count_chars_per_token_latin",
        "token_count_chars_per_token_cyrillic",
        "token_count_chars_per_token_cyrillic_json_escape",
        "token_count_chars_per_token_cjk",
        "token_count_chars_per_token_json_struct",
    )
    for ratios in RATIOS:
        rc = LoopConstants(**dict(zip(names, ratios, strict=True)))
        for text in CORPUS:
            emit({"case": "estimate", "text": text, "ratios": list(ratios), "tokens": estimate_tokens_python(text, rc)})


if __name__ == "__main__":
    main()
