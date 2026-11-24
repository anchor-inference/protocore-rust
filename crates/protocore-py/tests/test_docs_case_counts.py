# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The documents do not count the cases of a test file.

A count written next to a test's name was right the day it was written and wrong the next time
a case was added (`test_types_custom_init.py` was said to ask 72 questions and asked 82;
`test_types_big_integers.py` 40 and asked 39). What a test asks is read from the test; the
documents say what it compares, not how many questions it has. The counts the generators write
(a golden file's cases, checked by the generator's `--check`) are not about a test file.
"""
from __future__ import annotations

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
COUNT = r"\b\d[\d \u202f,]*\s+(?:cases|answers|questions|nodes of the probe)\b"
NEXT_TO_A_TEST = re.compile(rf"test_\w+\.py`?[^`]{{0,70}}?{COUNT}|{COUNT}[^`]{{0,50}}?`[\w/]*test_\w+\.py")


def _documents() -> list[Path]:
    return sorted([ROOT / "docs" / "native.md", *(ROOT / "docs" / "native").glob("*.md"), ROOT / "CHANGELOG.md"])


def test_a_document_does_not_count_the_cases_of_a_test_file() -> None:
    found = []
    for path in _documents():
        text = re.sub(r"\s+", " ", path.read_text(encoding="utf-8"))
        found += [f"{path.relative_to(ROOT)}: {match[0][:110]}" for match in NEXT_TO_A_TEST.finditer(text)]
    assert not found, "\n".join(found)


def test_the_rule_finds_what_it_is_for() -> None:
    for text in ("Test: `test_types_custom_init.py` (72 cases against the pin).",
                 "(`test_ctx_compaction_state_views.py` (189 answers; 74 differed)",
                 "Test: `test_types_big_integers.py` (40 cases against the\n pin).",
                 "82 cases of `test_types_custom_init.py`"):
        assert NEXT_TO_A_TEST.search(re.sub(r"\s+", " ", text)), text
    for text in ("golden `snapshot` (1 544 cases: 148 corpus payloads) | `golden_cases/snapshot.py --check`",
                 "`test_types_given_record.py` (the record read back is the pin's)"):
        assert not NEXT_TO_A_TEST.search(re.sub(r"\s+", " ", text)), text
