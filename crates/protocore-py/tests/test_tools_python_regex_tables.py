# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The reference's regular expressions match with Python's tables.

Python's ``\\s`` (``str.isspace()``) also matches the information separators
U+001C..U+001F, and its IGNORECASE folds ``i`` together with ``İ`` (U+0130)
and ``ı`` (U+0131); the ``regex`` crate's tables have neither. The crate reads
every pattern of the reference through ``text_analysis::pyre``, which spells
those out. The answers below are the pin's (the same test passes on it).
"""
from __future__ import annotations

import pytest

from protocore.providers.context_window import stated_window
from protocore.runtime.context import ledger


@pytest.mark.parametrize("text", ["MAX\u0130MUM context length is 4096", "max\u0131mum context length is 4096"])
def test_a_case_insensitive_pattern_folds_the_turkish_i(text: str) -> None:
    assert stated_window(text) == 4096


def test_the_information_separators_are_whitespace() -> None:
    # The url shape stops at whitespace, U+001C included.
    assert ledger.extract_identifiers("see https://x.y/a\x1cb now", from_tool_output=True) == [
        ("url", "https://x.y/a")]
