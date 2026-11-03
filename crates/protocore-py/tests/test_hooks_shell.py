# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel's shell safety policy against the pin's decisions.

``export/gate/golden/shell_safety.jsonl`` is what the pinned package decided on
the probe corpus (quoting, substitutions, variables, ``$IFS``, whitespace,
look-alike letters, random token sequences); the wheel must decide every
command the same way, with the same reason and pattern. Then what the
binding adds: a lone surrogate, a subclass that overrides a method, the
module's data.
"""
from __future__ import annotations

import dataclasses
import json
import re
from pathlib import Path

import pytest

from protocore.safety import shell
from protocore.safety.shell import DefaultShellSafetyPolicy, ShellPolicyDecision, ShellPolicyVerdict

GOLDEN = Path(__file__).resolve().parents[3] / "export" / "gate" / "golden" / "shell_safety.jsonl"


def test_the_policy_is_the_extensions() -> None:
    import protocore._rs as rs

    assert DefaultShellSafetyPolicy is rs.safety.shell.DefaultShellSafetyPolicy
    assert DefaultShellSafetyPolicy.__module__ == "protocore.safety.shell"


def test_every_decision_of_the_pin_is_the_wheels() -> None:
    policy = DefaultShellSafetyPolicy()
    wrong = []
    lines = GOLDEN.read_text(encoding="utf-8").splitlines()
    assert len(lines) > 15_000
    for line in lines:
        case = json.loads(line)
        got = policy.evaluate(case["command"])
        assert type(got) is ShellPolicyDecision
        if case["rule"] is None:
            ok = got == ShellPolicyDecision(verdict=ShellPolicyVerdict.allow)
        else:
            pattern, reason = shell._DENY_PATTERNS[case["rule"]]
            ok = got.verdict is ShellPolicyVerdict.deny and got.reason == reason and got.matched_pattern == pattern
        if not ok:
            wrong.append((case, got))
    assert not wrong, f"{len(wrong)} decisions differ, e.g. {wrong[:5]}"


def test_a_lone_surrogate_is_decided_as_the_pin_decides() -> None:
    policy = DefaultShellSafetyPolicy()
    # The pin's `re` treats every surrogate as it treats U+FFFD (checked per
    # atom by the pattern generator).
    assert policy.evaluate("su \udc80 -c id").verdict is ShellPolicyVerdict.deny
    assert policy.evaluate("echo \ud800").verdict is ShellPolicyVerdict.allow
    assert policy.evaluate("rm -rf /\udfff").verdict is ShellPolicyVerdict.allow


def test_the_decision_is_the_pins_frozen_dataclass() -> None:
    decision = DefaultShellSafetyPolicy().evaluate("sudo whoami")
    assert dataclasses.is_dataclass(decision)
    assert [f.name for f in dataclasses.fields(decision)] == ["verdict", "reason", "matched_pattern"]
    with pytest.raises(dataclasses.FrozenInstanceError):
        decision.reason = "x"  # type: ignore[misc]
    assert decision.reason == "privileged escalation: sudo forbidden"
    assert decision.matched_pattern == r"\bsudo\b"


def test_the_module_data_is_the_pins() -> None:
    assert shell._CMDPOS.startswith(r"(?:^|[;&|\n`]|\$\()")
    assert len(shell._DENY_PATTERNS) == 39
    assert all(isinstance(p, re.Pattern) and p.flags & re.IGNORECASE for p, _ in shell._COMPILED)
    assert [(p.pattern, r) for p, r in shell._COMPILED] == list(shell._DENY_PATTERNS)


def test_an_overridden_segment_check_is_used_by_the_walk() -> None:
    seen: list[str] = []

    class Audited(DefaultShellSafetyPolicy):
        def _evaluate_segment(self, segment: str) -> ShellPolicyDecision:
            seen.append(segment)
            if "forbidden-word" in segment:
                return ShellPolicyDecision(ShellPolicyVerdict.deny, "custom", "forbidden-word")
            return super()._evaluate_segment(segment)

    policy = Audited()
    assert policy.evaluate("ls && echo $(forbidden-word)").reason == "custom"
    assert seen[0] == "ls && echo $(forbidden-word)"
    seen.clear()
    assert policy.evaluate("ls && echo ok").verdict is ShellPolicyVerdict.allow
    assert seen == ["ls && echo ok", "ls", "echo ok"]
    assert policy.evaluate("sudo id").verdict is ShellPolicyVerdict.deny


def test_construction_takes_no_arguments_like_the_pins_class() -> None:
    with pytest.raises(TypeError):
        DefaultShellSafetyPolicy(1)  # type: ignore[call-arg]

    class WithInit(DefaultShellSafetyPolicy):
        def __init__(self, label: str) -> None:
            self.label = label

    assert WithInit("x").label == "x"
    assert WithInit("x").evaluate("ls").verdict is ShellPolicyVerdict.allow
