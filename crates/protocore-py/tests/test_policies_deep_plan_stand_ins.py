# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The plan steps of ``DeepStrategy`` that are not built answer with the loud
``UnbuiltError`` whatever arguments the pin's signature gives them: a stand-in
with a narrower signature fails with ``TypeError`` before it can say it is a
stand-in."""

import pytest
from protocore._rs import UnbuiltError
from protocore.runtime.loop_strategies import DeepStrategy


def test_the_forced_plan_call_refuses_with_the_pins_arguments():
    with pytest.raises(UnbuiltError, match=r"DeepStrategy\._fetch_plan is not built"):
        DeepStrategy()._fetch_plan(object(), object(), ["Read"])


def test_the_prompted_json_fallback_refuses_with_the_pins_arguments():
    with pytest.raises(UnbuiltError, match=r"DeepStrategy\._fetch_plan_fallback is not built"):
        DeepStrategy()._fetch_plan_fallback(object(), [], ["Read"], False, max_tokens=32)
