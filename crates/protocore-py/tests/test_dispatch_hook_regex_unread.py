# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A hook's ``$regex`` tool matcher, read with Python's tables, and loudly where it cannot be.

The pin compiles ``^(?:<pattern>)$`` with ``re`` (``query.py:6697-6704``). The
crate reads it with Python's ``\\s`` and case folding; a pattern the ``regex``
crate cannot read at all (a look-around, a backreference) is taken as one that
could match - the call goes the serial way - and a WARNING names the pattern,
where the pin would have matched it or refused it as no match.
"""
from __future__ import annotations

import logging

import pytest

from protocore.runtime import query


def test_the_information_separators_are_whitespace() -> None:
    assert query._hook_matchers_could_match_tool({"tool_name": {"$regex": r"Re\sad"}}, "Re\x1cad")
    assert not query._hook_matchers_could_match_tool({"tool_name": {"$regex": r"Re\Sad"}}, "Re\x1cad")


def test_a_pattern_the_crate_cannot_read_is_warned(caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.query"):
        assert query._hook_matchers_could_match_tool({"tool_name": {"$regex": "(?<=x)y"}}, "xy")
    warned = [r for r in caplog.records if "hook_matcher.regex_unread" in r.getMessage()]
    assert warned and 'pattern="(?<=x)y"' in warned[0].getMessage()
