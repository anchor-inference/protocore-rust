# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host policy's ``ToolPermissionDecision`` crosses the port as the crate's.

The decision a host ``IToolSafetyPolicy.evaluate`` returns is read field by
field (outcome, reason, stage, modified input, approval token) and handed back
as the facade's frozen dataclass; a value JSON cannot carry in the modified
input is refused, not altered.
"""
from __future__ import annotations

import dataclasses

import pytest

from protocore._rs import native as ext
from protocore.runtime.tool_permission import (
    PermissionStage,
    ToolPermissionDecision,
    ToolPermissionOutcome,
)

roundtrip = getattr(ext, "_permission_decision_roundtrip", None)
pytestmark = pytest.mark.skipif(roundtrip is None, reason="needs a wheel built with rt-testing")


def test_every_field_survives_the_crossing() -> None:
    decision = ToolPermissionDecision(
        outcome=ToolPermissionOutcome.require_approval,
        reason="needs a human",
        stage=PermissionStage.hook,
        modified_input={"path": "a", "n": 3},
        approval_token="tok-1",
    )
    back = roundtrip(decision)
    assert type(back) is ToolPermissionDecision
    assert back == decision
    assert back.outcome is ToolPermissionOutcome.require_approval
    assert back.stage is PermissionStage.hook
    assert back.requires_approval and not back.allowed


def test_the_defaults_cross_as_the_defaults() -> None:
    back = roundtrip(ToolPermissionDecision(outcome=ToolPermissionOutcome.allow))
    assert back == ToolPermissionDecision(outcome=ToolPermissionOutcome.allow)
    assert back.modified_input is None and back.approval_token is None
    assert back.stage is PermissionStage.default and back.reason == ""


def test_a_deny_stays_a_deny() -> None:
    back = roundtrip(
        ToolPermissionDecision(
            outcome=ToolPermissionOutcome.deny, reason="no", stage=PermissionStage.safety_policy
        )
    )
    assert back.denied and back.reason == "no" and back.stage is PermissionStage.safety_policy


def test_an_object_with_the_same_attributes_is_read_too() -> None:
    @dataclasses.dataclass
    class Mine:
        outcome: str = "deny"
        reason: str = "mine"
        stage: str = "rate_limit"
        modified_input: dict | None = None
        approval_token: str | None = None

    back = roundtrip(Mine())
    assert back == ToolPermissionDecision(
        outcome=ToolPermissionOutcome.deny, reason="mine", stage=PermissionStage.rate_limit
    )


def test_an_outcome_the_contract_does_not_have_is_a_value_error() -> None:
    @dataclasses.dataclass
    class Bad:
        outcome: str = "maybe"
        reason: str = ""
        stage: str = "default"
        modified_input: dict | None = None
        approval_token: str | None = None

    with pytest.raises(ValueError, match='"maybe" is not a ToolPermissionOutcome'):
        roundtrip(Bad())


def test_a_modified_input_json_cannot_carry_is_refused() -> None:
    decision = ToolPermissionDecision(
        outcome=ToolPermissionOutcome.allow, modified_input={"blob": object()}
    )
    with pytest.raises((TypeError, ValueError)):
        roundtrip(decision)
