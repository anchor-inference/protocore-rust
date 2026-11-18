# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A verdict's reason that is no JSON data reaches the error event as its text, loudly.

The pin puts ``getattr(reason, "value", reason)`` itself into the terminal
error event's payload (``query.py:6403``); a reason that is JSON data (text, a
number, a list, a mapping) is carried as it is here too
(``test_stream_classified_reason.py``). Any other object cannot be held by the
event's payload: its ``str()`` is carried instead, and a WARNING names the
type, so the host is told.
"""
from __future__ import annotations

import logging

import pytest

from test_stream_classified_reason import _error_payload


class _Opaque:
    def __str__(self) -> str:
        return "opaque-reason"


async def test_a_reason_that_is_no_data_is_carried_as_text_and_warned(caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.query"):
        payload = await _error_payload(_Opaque())
    assert payload["classified_reason"] == "opaque-reason"
    warned = [r for r in caplog.records if "classified_reason_not_data" in r.getMessage()]
    assert warned and "type=_Opaque" in warned[0].getMessage()
    assert warned[0].levelno == logging.WARNING


async def test_a_list_reason_is_carried_as_the_list() -> None:
    payload = await _error_payload(["throttled", 429])
    assert payload["classified_reason"] == ["throttled", 429]
