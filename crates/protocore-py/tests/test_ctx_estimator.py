# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The token estimator holds no message alive and answers a repeat cheaply."""
from __future__ import annotations

import gc
import sys
import time

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.runtime.context import compaction as c

BODY = "Строка русского текста, JSON {\"k\": 1}, latin words, 日本語 " * 40


def _history(n: int, marker: str = "m") -> list[Message]:
    return [
        Message(role=MessageRole.user, content_blocks=[TextBlock(text=f"{marker}{i} {BODY}")])
        for i in range(n)
    ]


def test_an_estimate_keeps_no_reference_to_the_message():
    rc = LoopConstants()
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="z" * 100_000)])
    before = sys.getrefcount(message)
    c.estimate_history_tokens([message], rc)
    c.estimate_message_tokens(message, rc)
    owned = c.TokenEstimator()
    owned.estimate_history([message], rc)
    owned.estimate_message(message, rc)
    gc.collect()
    assert sys.getrefcount(message) == before
    assert len(owned) == 1


def test_a_dead_message_is_not_answered_for_a_new_one_at_its_address():
    rc = LoopConstants()
    owned = c.TokenEstimator()
    for i in range(200):
        text = "a" if i % 2 else "a " * 400
        m = Message(role=MessageRole.user, content_blocks=[TextBlock(text=text)])
        assert owned.estimate_message(m, rc) == c.TokenEstimator().estimate_message(m, rc)
        del m


def test_the_bound_is_kept_and_a_history_longer_than_it_is_walked_once():
    rc = LoopConstants()
    bound = 64
    owned = c.TokenEstimator(max_entries=bound)
    history = _history(bound * 6)
    started = time.perf_counter()
    first = owned.estimate_history(history, rc)
    cold = time.perf_counter() - started
    assert len(owned) == bound
    started = time.perf_counter()
    for _ in range(5):
        assert owned.estimate_history(history, rc) == first
    warm = (time.perf_counter() - started) / 5
    assert len(owned) == bound
    assert first == c.TokenEstimator().estimate_history(history, rc)
    # Past the bound every message of a pass used to be walked again.
    assert warm * 5 < cold, (cold, warm)


def test_clearing_forgets_and_answers_the_same():
    rc = LoopConstants()
    owned = c.TokenEstimator()
    history = _history(10)
    first = owned.estimate_history(history, rc)
    owned.clear()
    assert len(owned) == 0
    assert owned.estimate_history(history, rc) == first
    assert owned.estimate_history_uncalibrated(history, rc) == c.estimate_history_tokens_uncalibrated(history, rc)
