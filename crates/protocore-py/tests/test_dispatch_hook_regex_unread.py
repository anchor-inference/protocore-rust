# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A hook's ``$regex`` tool matcher, read as ``re`` reads it, and loudly once where it cannot be.

The pin compiles ``^(?:<pattern>)$`` with ``re`` at every call
(``query.py:6697-6704``) and answers "no match" for a pattern ``re`` refuses.
The crate reads the pattern with ``re``'s grammar and tables
(``runtime::text_analysis::pyre``: look-arounds and backreferences included),
compiles it once, and answers as the pin. A pattern ``re`` reads and the
crate does not (``\\N{...}``) is taken as one that could match - the call
goes the serial way - with one WARNING for the pattern, not one per call.
"""
from __future__ import annotations

import logging

import pytest

from protocore.runtime import query


def test_the_information_separators_are_whitespace() -> None:
    assert query._hook_matchers_could_match_tool({"tool_name": {"$regex": r"Re\sad"}}, "Re\x1cad")
    assert not query._hook_matchers_could_match_tool({"tool_name": {"$regex": r"Re\Sad"}}, "Re\x1cad")


#: (pattern, tool name, the pin's answer), asked of the pin's ``re``.
PIN_ANSWERS = [
    ("(?<=x)y", "xy", False),
    ("(?!Bash).*", "Read", True),
    ("(?!Bash).*", "Bash", False),
    (r"(\w)\1.*", "aab", True),
    (r"(\w)\1.*", "abc", False),
    ("(?i:read)", "READ", True),
    ("Re(?=a)ad", "Read", True),
    (r"\bRead\b", "Read", True),
    ("[", "Read", False),
    ("(?i)REad", "rEAD", False),
    ("Read$", "Read\n", True),
    ("mcp__.*__get_.*", "mcp__github__get_issue", True),
]


@pytest.mark.parametrize(("pattern", "tool", "answer"), PIN_ANSWERS)
def test_a_pattern_is_answered_as_the_pin_answers_it(
    pattern: str, tool: str, answer: bool, caplog: pytest.LogCaptureFixture
) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.query"):
        assert query._hook_matchers_could_match_tool({"tool_name": {"$regex": pattern}}, tool) is answer
    assert not [r for r in caplog.records if "hook_matcher.regex_unread" in r.getMessage()]


def test_a_pattern_the_crate_cannot_read_is_warned_once(caplog: pytest.LogCaptureFixture) -> None:
    pattern = r"\N{LATIN SMALL LETTER R}ead"
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.query"):
        for _ in range(50):
            assert query._hook_matchers_could_match_tool({"tool_name": {"$regex": pattern}}, "Write")
    warned = [r for r in caplog.records if "hook_matcher.regex_unread" in r.getMessage()]
    assert len(warned) == 1
    assert f"pattern={pattern!r}".replace("'", '"') in warned[0].getMessage()
