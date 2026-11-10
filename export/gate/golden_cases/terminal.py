#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of the terminal area, recorded on the pinned package.

Run with the interpreter of the pinned upstream package; it writes
``export/gate/golden/terminal.jsonl``, which
``crates/protocore/tests/terminal_golden.rs`` replays on the crate:

    python export/gate/golden_cases/terminal.py --out export/gate/golden/terminal.jsonl
    python export/gate/golden_cases/terminal.py --check

One JSON object per line: ``{"case", "fn", "input", "output"}``. ``fn`` is one
of ``narration`` (``leading_narration_span``), ``normalise``, ``same_file``,
``declared_paths``, ``format_map`` (a continue-message template through
``_SafeFormatDict``; an error is ``{"error": message}``), ``notification_text``,
``restricted_policy``, ``outcome_of``, ``finalize_floor``.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/terminal.py", "terminal.jsonl", ["--out", "{out}"],
                           to_file=True))

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.runtime import answer_narration, longfile_convergence, pending_reads, soft_stop

OUT = Path(__file__).resolve().parents[1] / "golden" / "terminal.jsonl"

CASES: list[dict[str, Any]] = []


def case(name: str, fn: str, given: Any, output: Any) -> None:
    CASES.append({"case": name, "fn": fn, "input": given, "output": output})


# ---- narration ---------------------------------------------------------------

NARRATION_TEXTS = [
    "Теперь у меня есть все материалы. Составлю итоговый обзор.\n\nОбзор охватывает пять аспектов.",
    "Now I have a good collection of sources. Let me compile the article.\n\nThe article follows.",
    "У меня есть все данные, которые вы просили.",
    "Составлю обзор.",
    "Все материалы собраны. Ниже — полный связный обзор, собранный из всех источников.",
    "Получил содержимое четырёх файлов. Собставлю полный обзор. Обзор: всё хорошо.",
    "Файлы прочитаны. Теперь у меня достаточно данных для формирования итогового ответа. Ответ.",
    "I've gathered enough material to write the summary.  I'll write it now. Here is the summary.",
    "Все материалы собраны. Составлю обзор на 3 страницы.",
    "Обзор охватывает пять аспектов… Ниже — полный связный обзор.",
    "Достаточно информации! Перейду к ответу? Да.",
    "We have all the data we need. Let's write the review.\tThe review: done.",
    "",
    "   \n\n",
    "Итак, все файлы собраны. Составлю ответ.",
    "У МЕНЯ ЕСТЬ ВСЕ ИСТОЧНИКИ. НАПИШУ СТАТЬЮ. Статья.",
    "Все материалы собраны.\nСоставлю итоговый обзор. Текст",
]


def narration_cases() -> None:
    for index, text in enumerate(NARRATION_TEXTS):
        for scan_chars in (600, 40, 0, -5):
            for complete in (True, False):
                span = answer_narration.leading_narration_span(
                    text, scan_chars=scan_chars, complete=complete
                )
                case(
                    f"narration-{index}-{scan_chars}-{complete}",
                    "narration",
                    {"text": text, "scan_chars": scan_chars, "complete": complete},
                    {"length": span.length, "settled": span.settled},
                )
        # A live stream: every prefix the stream could have shown.
        for cut in range(0, len(text) + 1, 5):
            prefix = text[:cut]
            span = answer_narration.leading_narration_span(prefix, scan_chars=600, complete=False)
            case(
                f"narration-{index}-prefix-{cut}",
                "narration",
                {"text": prefix, "scan_chars": 600, "complete": False},
                {"length": span.length, "settled": span.settled},
            )


# ---- pending reads -----------------------------------------------------------

PATHS = [
    "reports/a.md",
    "./reports/a.md",
    "././reports/a.md/",
    "/workspace/reports/a.md",
    "reports\\a.md",
    " reports/a.md \t",
    "a.md",
    "xa.md",
    "b/a.md",
    "",
    "/",
    "\u2003reports/a.md\u2003",
]


def pending_cases() -> None:
    for path in PATHS:
        case(f"normalise-{path!r}", "normalise", {"path": path}, pending_reads._normalise(path))
    for left in PATHS:
        for right in PATHS:
            case(
                f"same_file-{left!r}-{right!r}",
                "same_file",
                {"declared": left, "read": right},
                pending_reads._same_file(left, right),
            )
    key = "protocore.pending_reads"
    for name, metadata in [
        ("none", None),
        ("empty", {}),
        ("list", {key: ["a.md", " b.md ", "", "  ", "c.md"]}),
        ("not-list", {key: "a.md"}),
        ("mixed", {key: ["a.md", 3, None, True, "d.md"]}),
        ("other-key", {"x": ["a.md"]}),
    ]:
        case(f"declared-{name}", "declared_paths", {"metadata": metadata},
             list(pending_reads._declared_paths(metadata)))


# ---- long-file convergence ---------------------------------------------------

FIELDS = {
    "path": "/workspace/big.py",
    "file_bytes": 1234567,
    "file_lines": 42,
    "expected_floor_bytes": 4096,
    "tail": "end of {tail}",
}

TEMPLATES = [
    "INCOMPLETE {path} has {file_bytes} bytes and {bytes} more. Tail: {tail}.",
    "{{literal}} {path!r} {file_lines:>6} {file_bytes:,} {file_bytes:_}",
    "{path:<20}|{tail:^20}|",
    "plain text",
    "}",
    "{",
    "{0}",
    "{}",
    "{unknown!r}",
    "{unknown:>10}",
    "НЕПОЛНАЯ {path} — {file_bytes} байт и {bytes} ещё.",
]


def format_cases() -> None:
    for index, template in enumerate(TEMPLATES):
        try:
            output: Any = template.format_map(longfile_convergence._SafeFormatDict(FIELDS))
        except (ValueError, IndexError, KeyError) as exc:
            output = {"error": str(exc)}
        case(f"format-{index}", "format_map", {"template": template, "fields": FIELDS}, output)
    for floor, fraction in [(4096, 1.0), (4096, 0.75), (1, 0.5), (3, 0.1), (100, 0.333)]:
        rc = LoopConstants(longfile_expected_floor_bytes=floor, longfile_min_finalize_fraction=fraction)
        case(f"floor-{floor}-{fraction}", "finalize_floor",
             {"longfile_expected_floor_bytes": floor, "longfile_min_finalize_fraction": fraction},
             longfile_convergence._finalize_floor(rc))


# ---- soft stop ---------------------------------------------------------------


def soft_stop_cases() -> None:
    rc = LoopConstants()
    engine = SimpleNamespace(config=SimpleNamespace(rc=rc))
    for cause in [*sorted(soft_stop.CAUSES), "bogus"]:
        case(f"notice-{cause}", "notification_text", {"cause": cause},
             soft_stop.notification_text(engine, cause_name=cause))
        case(f"outcome-{cause}", "outcome_of", {"cause": cause}, soft_stop.outcome_of(cause).value)
    policy = ToolVisibilityPolicy(
        visible={"Read", "Done"}, blocked={"Bash"}, pinned={"Read", "Done"},
        forced_pinned={"Done", "Grep"},
    )
    for allowed in [frozenset(), frozenset({"Done"}), frozenset({"Done", "FinalizeFile"})]:
        narrowed = soft_stop.restricted_policy(policy, allowed)
        case(
            f"restricted-{sorted(allowed)}",
            "restricted_policy",
            {
                "policy": {key: sorted(value) for key, value in policy.model_dump(mode="json").items()},
                "allowed": sorted(allowed),
            },
            {key: sorted(value) for key, value in narrowed.model_dump(mode="json").items()},
        )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args()
    narration_cases()
    pending_cases()
    format_cases()
    soft_stop_cases()
    with args.out.open("w", encoding="utf-8") as fh:
        for item in CASES:
            fh.write(json.dumps(item, ensure_ascii=False, sort_keys=False) + "\n")


if __name__ == "__main__":
    main()
