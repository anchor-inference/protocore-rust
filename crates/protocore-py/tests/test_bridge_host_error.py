# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the turn reads of a host's `LLMError` verdict, against the reference's lift."""
from __future__ import annotations

import math

import pytest

from protocore._rs import native as _native
from protocore.contracts import llm

pytestmark = pytest.mark.skipif(
    not hasattr(_native, "_read_llm_error"), reason="a wheel without the bridge's test aids"
)


class _Verdict:
    def __init__(self, **kw):
        self.__dict__.update(kw)


def _with(verdict):
    err = llm.LLMProviderError("boom")
    err.classified = verdict
    return err


@pytest.mark.parametrize(
    ("wait", "expected"),
    [
        (float("inf"), math.inf),
        (2.5, 2.5),
        (3, 3.0),
        ("4", 4.0),
        ("inf", math.inf),
        (-1, None),
        (0.0, None),
        (float("nan"), None),
        (True, None),
    ],
)
def test_a_wait_of_a_foreign_verdict_is_the_references(wait, expected):
    read = _native._read_llm_error(_with(_Verdict(reason="timeout", retry_after_seconds=wait)))
    assert read is not None
    assert read[2] == expected
    # The reference's own lift agrees.
    assert llm._positive_seconds(wait) == expected or (expected is None and llm._positive_seconds(wait) is None)
