# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Runs of the engine on the wheel against the pin (``test_engine_surface_probe.py``).

A text turn without tools gives the pin's events, payload for payload - the
``hook_fired`` of ``UserPromptSubmit`` included, whose outcome says whether
the host's hook manager answered or raised and was isolated - with the
consuming task as ``_current_turn_task`` inside the ``async for`` and
``None`` after it; ``stop()`` from the body sets the flag only.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_engine_surface_probe.py")


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout.strip().splitlines()[-1])


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


#: Events the native turn does not emit yet, with the area that brings them.
NOT_YET: dict[str, str] = {}


def _without_pending(run: list) -> list:
    return [e for e in run if not (isinstance(e, list) and isinstance(e[0], str) and e[0] in NOT_YET)]


def test_a_text_turn_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert _without_pending(wheel["text_turn"]) == _without_pending(pin["text_turn"])


def test_a_continuation_of_nothing_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert wheel["continuation_of_nothing"] == pin["continuation_of_nothing"]


def test_a_text_turn_is_the_pins_event_for_event(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert wheel["text_turn"] == pin["text_turn"]


def test_a_stop_from_the_body_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert wheel["text_turn_stop_inside"] == pin["text_turn_stop_inside"]


def test_a_stop_on_the_first_of_three_deltas_keeps_what_the_pin_keeps(
    answers: tuple[dict, dict],
) -> None:
    # The stop flag is read at every delta of the stream: one delta reaches
    # the reader and ``a`` the history, the rest of the stream is not read.
    pin, wheel = answers
    case = "stop_on_the_first_of_three_deltas"
    assert _without_pending(wheel[case]) == _without_pending(pin[case])
    assert wheel[case][-1] == [["user", "hello"], ["assistant", "a"]]


@pytest.mark.parametrize("case", ["cache_observer_records", "cache_observer_raises"])
def test_the_cache_observer_is_called_as_the_pin_calls_it(
    answers: tuple[dict, dict], case: str
) -> None:
    # One call per usage envelope, on the loop's thread, with the pin's
    # arguments; a raise from it fails the attempt as the pin's does.
    pin, wheel = answers
    assert _without_pending(wheel[case]) == _without_pending(pin[case])
    assert wheel[case][-1]["observations"] == [
        {"tenant_id": "t", "cache_read_tokens": 300, "prompt_tokens": 400,
         "cache_breakpoint_count": 1}
    ]


@pytest.mark.parametrize(
    "case", ["idle_without_retries_or_wind_down", "idle_after_the_first_delta"]
)
def test_a_provider_that_goes_silent_meets_the_pins_idle_watchdog(
    answers: tuple[dict, dict], case: str
) -> None:
    # The watchdog cuts the stream after the idle budget with the pin's
    # error. With retries and the wind-down off the run fails on it event for
    # event; with them on (the defaults), the retry is a restart of the turn,
    # not built yet: the wheel ends there with UnbuiltError, after the pin's
    # events up to the retry's state change.
    pin, wheel = answers
    if case == "idle_without_retries_or_wind_down":
        assert wheel[case] == pin[case]
        return
    retry = next(i for i, e in enumerate(pin[case]) if isinstance(e, list) and e[0] == "state_changed"
                 and e[1].get("reason") == "transient_llm_error_retry")
    assert wheel[case][:retry] == pin[case][:retry]
    assert wheel[case][retry][0] == "raised" and wheel[case][retry][1] == "UnbuiltError"


@pytest.mark.parametrize(
    "case",
    ["foreign_verdict", "foreign_verdict_permanent_reason", "foreign_verdict_known_reason"],
)
def test_a_host_verdict_of_its_own_type_reaches_the_terminal_as_the_pins(
    answers: tuple[dict, dict], case: str
) -> None:
    # A verdict object that is not the contract's ProviderFailure: the error
    # event carries its reason whatever the taxonomy and each of its flags,
    # should_compress included; the cause carries it lifted (a reason outside
    # the enumeration as unknown, retryable from the error when the verdict's
    # is not a bool, the wait parsed from a string).
    pin, wheel = answers
    assert wheel[case] == pin[case]


def test_the_hook_outcome_is_a_success(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    fired = [e for e in wheel["text_turn"] if isinstance(e, list) and e[0] == "hook_fired"]
    assert fired and fired[0][1] == {"hook_event": "user_prompt_submit", "outcome": "success"}
    assert fired == [e for e in pin["text_turn"] if isinstance(e, list) and e[0] == "hook_fired"]
