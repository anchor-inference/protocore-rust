# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The private names of ``runtime.tool_dispatch``, ``runtime.query_engine``
and ``contracts.types`` against the pin.

``test_dispatch_private_names_probe.py`` asks the same questions of the
pinned checkout and of the wheel; every answer must be the pin's, edge inputs
included. Where the wheel differs, the difference is listed here:

* ``ARGUMENT_WORDING``: the message of a ``TypeError`` for a call the
  signature refuses (too many positional arguments, a missing keyword-only
  one) is PyO3's, not the interpreter's; the type is the same.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_dispatch_private_names_probe.py")

#: Calls refused by the signature: the exception type is compared, not the wording.
ARGUMENT_WORDING = {
    "ct._reject_non_finite_floats.positional",
    "td._contract_hallucination_hint.positional_flag",
    "td._metadata_flag.no_default",
    "td._record_tool_call_soft_cap_warning.positional",
    "td._resolve_tool_timeout_seconds.positional",
}

#: Every name the probe must have asked about, by its module's prefix.
NAMES = {
    "td": [
        "_ARGUMENT_ERRORS", "_CONTRACT_HALLUCINATION", "_ERROR_URL_PATTERN", "_FILE_PATH_REGEX", "_HEX_TOKEN_RE",
        "_NUMBER_RE", "_QUOTED_REGEX", "_SHELL_CMD_MISSING_PATTERNS", "_STRING_TYPE_VALIDATION_PATTERN",
        "_TIMEOUT_DURATION_RE", "_UUID_RE", "_admission_deferred", "_annotate_tool_result_event",
        "_append_soft_cap_warning_to_content", "_coerce_non_negative_int", "_contract_hallucination_hint",
        "_declared_allowlist", "_dispatch_replay_metadata", "_invoke_tool_raced_with_cancel", "_logger",
        "_merge_soft_cap_warning_metadata", "_metadata_flag", "_nesting_exceeds",
        "_record_tool_call_soft_cap_warning", "_resolve_max_data_nesting_depth", "_resolve_tool_timeout_seconds",
        "_run_cancel_event", "_run_constants", "_tool_cancel_drain_seconds", "_unseen_tool_signature",
    ],
    "qe": [
        "PromptAnchor", "_READER_TURN_INTERIOR_EVENT_TYPES", "_REQUIRED_CONTINUITY_FIELDS", "_RunContinuity",
        "_as_snapshot_count", "_logger", "_parse_prompt_anchor", "_parse_request_manifest_reference",
        "_parse_run_continuity", "_parse_step_settings",
    ],
    "ct": [
        "_ORIGIN_BY_RECOVERY_KIND", "_ORIGIN_VALUES", "_cap_tool_images", "_reject_non_finite_floats",
        "_scan_for_non_finite",
    ],
}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    reference = os.environ.get("PROTOCORE_REFERENCE_PYTHON", sys.executable)
    return _answers(reference, str(tree)), _answers(sys.executable)


def test_every_name_is_asked(answers) -> None:
    pin, _ = answers
    for prefix, names in NAMES.items():
        for name in names:
            assert any(case == f"{prefix}.{name}" or case.startswith(f"{prefix}.{name}.") for case in pin), name


def test_no_name_is_a_stand_in() -> None:
    import protocore._rs as rs

    unbuilt = set(rs.unbuilt_names())
    modules = {"td": "protocore.runtime.tool_dispatch", "qe": "protocore.runtime.query_engine",
               "ct": "protocore.contracts.types"}
    left = [f"{modules[p]}.{n}" for p, names in NAMES.items() for n in names if f"{modules[p]}.{n}" in unbuilt]
    assert left == []


def test_the_wheel_answers_as_the_pin(answers) -> None:
    pin, wheel = answers
    assert sorted(pin) == sorted(wheel)
    differ = {}
    for case, expected in pin.items():
        got = wheel[case]
        if case in ARGUMENT_WORDING:
            assert expected[:2] == got[:2] == ["raised", "TypeError"], (case, expected, got)
            continue
        if got != expected:
            differ[case] = {"pin": expected, "wheel": got}
    assert not differ, json.dumps(differ, indent=1)[:12000]


def test_subclass_of_the_anchor_takes_its_own_init() -> None:
    from protocore.runtime.query_engine import PromptAnchor

    class Counted(PromptAnchor):
        def __init__(self, model: str, *, tokens: int) -> None:
            super().__init__(model, tokens, ())

    made = Counted("m", tokens=3)
    assert (made.model, made.prompt_tokens, made.prefix) == ("m", 3, ())
    assert isinstance(made, PromptAnchor)


def test_the_frozen_dataclass_helpers_claim_no_module() -> None:
    import os.path

    import protocore.runtime.query_engine  # noqa: F401 - installs the frozen classes

    claimed = [name for name, module in list(sys.modules.items())
               if name.startswith("protocore") and getattr(module, "__file__", None)
               and not os.path.isabs(module.__file__)]
    assert claimed == []
