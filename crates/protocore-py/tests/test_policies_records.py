# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The policies area's records and ledgers on the wheel, against the pin's own.

The pin's ``usage``, ``usage_ledger``, ``lanes``, ``telemetry`` and
``execution_profile`` are loaded straight from the pinned checkout under a
private name and asked what the extension's module is asked.
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it); without it
the checkout of ``export/UPSTREAM``'s commit under ``export/pinned/`` is used.
"""
from __future__ import annotations

import importlib.util
import math
import os
import sys
from pathlib import Path

import pytest

import protocore.runtime.execution_profile as native_profile
import protocore.runtime.lanes as native_lanes
import protocore.runtime.telemetry as native_telemetry
import protocore.runtime.usage as native_usage
import protocore.runtime.usage_ledger as native_ledger
from protocore.contracts.runtime_constants import LoopConstants


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _load(relative: str):
    source = _pinned_tree() / "protocore" / relative
    assert source.is_file(), f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE"
    name = "_pinned_" + relative.replace("/", "_").removesuffix(".py")
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module



pin_lanes = _load("runtime/lanes.py")
pin_telemetry = _load("runtime/telemetry.py")
pin_usage = _load("runtime/usage.py")
pin_ledger = _load("runtime/usage_ledger.py")
pin_profile = _load("runtime/execution_profile.py")


def outcome(call):
    try:
        return ("ok", call())
    except Exception as exc:  # noqa: BLE001 - the outcome is what is compared
        return (type(exc).__name__, str(exc))


def on(rc_cls, **fields):
    return rc_cls(**fields)


# ---- usage -----------------------------------------------------------------

def test_token_usage_is_the_pins_dataclass():
    import dataclasses

    assert dataclasses.is_dataclass(native_usage.TokenUsage)
    assert [f.name for f in dataclasses.fields(native_usage.TokenUsage)] == [
        f.name for f in dataclasses.fields(pin_usage.TokenUsage)
    ]


def test_token_usage_counts_as_the_pin_counts():
    for module in (native_usage, pin_usage):
        usage = module.TokenUsage()
        usage.add(input_tokens=40, output_tokens=5, cache_read_tokens=30)
        usage.add(output_tokens=1, cache_creation_tokens=4)
        assert usage.to_dict() == {
            "input_tokens": 40, "output_tokens": 6, "cache_read_tokens": 30, "cache_creation_tokens": 4,
            "this_turn_input": 40, "this_turn_output": 6, "this_turn_cache_read": 30,
            "this_turn_cache_creation": 4,
        }
        assert usage.this_turn_total() == 46
        # The cached share of the whole prompt: input already holds the cache.
        assert usage.this_turn_cache_hit_rate() == 30 / 40
        usage.reset_turn()
        assert usage.this_turn_total() == 0 and usage.this_turn_cache_hit_rate() == 0.0
        assert usage.input_tokens == 40
        assert module.TokenUsage.from_dict(usage.to_dict()) == usage
        assert module.TokenUsage.from_dict({"input_tokens": "7", "output_tokens": 2.9}).to_dict()[
            "input_tokens"
        ] == 7


def test_token_usage_refuses_what_the_pin_refuses():
    for data in ({"input_tokens": "x"}, {"input_tokens": None}, {"output_tokens": [1]}):
        assert outcome(lambda: native_usage.TokenUsage.from_dict(data)) == outcome(
            lambda: pin_usage.TokenUsage.from_dict(data)
        )
    for bad in ("1", None):
        # The text of an in-place `+=` differs from that of `+`; the class is the pin's.
        assert outcome(lambda: native_usage.TokenUsage().add(input_tokens=bad))[0] == outcome(
            lambda: pin_usage.TokenUsage().add(input_tokens=bad)
        )[0]


# ---- usage ledger ----------------------------------------------------------

def _rc(**fields):
    from protocore.contracts.runtime_constants import LoopConstants

    return LoopConstants(**fields)


def test_ledger_appends_and_reads_as_the_pin():
    for module in (native_ledger, pin_ledger):
        rc = _rc(usage_ledger_enabled=True)
        rows = module.append_usage([], kind="llm", run_id="r", input_tokens=3, output_tokens=4, success=True, rc=rc)
        rows = module.append_usage(rows, kind="tool", run_id="r", input_tokens=1, output_tokens=0, success=False,
                                   operation_id="op", rc=rc)
        assert [row.seq for row in rows] == [1, 2]
        assert rows[1].to_dict() == {"seq": 2, "kind": "tool", "run_id": "r", "operation_id": "op",
                                     "input_tokens": 1, "output_tokens": 0, "success": False}
        assert rows[0].operation_id is None
        assert module.session_total(rows) == 8
        assert [row.seq for row in module.from_seq(rows, 1)] == [2]
        off = module.append_usage(rows, kind="llm", run_id="r", input_tokens=1, output_tokens=1, success=True,
                                  rc=_rc())
        assert off == rows and off is not rows
        assert outcome(lambda: module.refuse_ledger_when_disabled(False)) == ("ValueError", "usage_ledger_disabled")
        assert module.refuse_ledger_when_disabled(True) is None


# ---- lanes -----------------------------------------------------------------

def _lane_story(module):
    rc = _rc(lanes_enabled=True, lanes_max_per_session=3)
    seen = []
    lanes = module.ensure_main([], model="m", toolset=("a",))
    seen.append([lane.to_dict() for lane in lanes])
    seen.append(outcome(lambda: [x.to_dict() for x in module.ensure_main(lanes)]))
    lanes = module.create_lane(lanes, lane_id="rev", cursor=2, model="m2", toolset=("b", "c"), rc=rc)
    seen.append([lane.to_dict() for lane in lanes])
    seen.append(outcome(lambda: module.create_lane(lanes, lane_id="rev", cursor=0, model="", toolset=(), rc=rc)))
    lanes = module.create_lane(lanes, lane_id="x", cursor=0, model="", toolset=(), rc=rc)
    seen.append(outcome(lambda: module.create_lane(lanes, lane_id="y", cursor=0, model="", toolset=(), rc=rc)))
    seen.append(outcome(lambda: module.create_lane(lanes, lane_id="z", cursor=0, model="", toolset=(), rc=_rc())))
    seen.append(outcome(lambda: module.acquire_lane(lanes, "nope", "o")))
    lanes = module.acquire_lane(lanes, "main", "alice")
    seen.append(outcome(lambda: module.acquire_lane(lanes, "main", "bob")))
    seen.append(module.reviewer_blocks_main(lanes))
    lanes = module.acquire_lane(lanes, "rev", "alice")
    seen.append(module.reviewer_blocks_main(lanes))
    module.mark_diverged(lanes, "rev")
    seen.append(module.reviewer_blocks_main(lanes))
    module.release_lane(lanes, "main", "alice")
    seen.append(module.reviewer_blocks_main(lanes))
    seen.append([lane.to_dict() for lane in lanes])
    seen.append(module.reviewer_blocks_main([]))
    seen.append(outcome(lambda: module.refuse_lanes_when_disabled(False)))
    return seen


def test_lanes_behave_as_the_pins():
    assert _lane_story(native_lanes) == _lane_story(pin_lanes)
    assert native_lanes.MAIN == pin_lanes.MAIN


# ---- telemetry -------------------------------------------------------------

def test_spans_behave_as_the_pins():
    assert native_telemetry.SPAN_NAMES == pin_telemetry.SPAN_NAMES
    for module in (native_telemetry, pin_telemetry):
        on_rc = _rc(telemetry_spans_enabled=True)
        assert module.start_span("tool", rc=_rc()) is None
        assert module.start_span("nonsense", rc=_rc()) is None
        assert outcome(lambda: module.start_span("nonsense", rc=on_rc)) == ("ValueError", "unknown_span")
        span = module.start_span("tool", rc=on_rc, tool="Read", n=1)
        assert span.to_dict() == {"name": "tool", "attributes": {"tool": "Read", "n": 1}}
        assert module.mark_recovery(None, intent_id="i") is None
        assert module.mark_recovery(span, intent_id="i") is span
        assert span.attributes == {"tool": "Read", "n": 1, "recovery": True, "intent_id": "i"}
        assert [module.is_prometheus_safe_label(k) for k in ("run_id", "lane_id", "tool", "session_id")] == [
            False, False, True, False,
        ]


# ---- execution profile -----------------------------------------------------

def test_the_plan_profile_masks_as_the_pin_does():
    from protocore.contracts.tool_registry import ToolVisibilityPolicy
    from protocore.contracts.tool_roles import ToolRole, ToolRoleMap

    CONVENTIONAL_TOOL_ROLES = ToolRoleMap.declare({
        "Read": [ToolRole.reads_path],
        "Write": [ToolRole.writes_path],
        "Edit": [ToolRole.edits_path],
        "Bash": [ToolRole.runs_shell],
        "Agent": [ToolRole.delegates_work, ToolRole.never_delegated],
    })

    rc = _rc(execution_profile_plan_enabled=True, execution_profile_plan_tools="Read, Glob,,Grep ")
    policies = [
        ToolVisibilityPolicy(),
        ToolVisibilityPolicy(visible=frozenset({"Read", "Write"}), blocked=frozenset({"X"}),
                             pinned=frozenset({"Write", "Read"}), forced_pinned=("Write", "Read")),
    ]
    for policy in policies:
        for profile in ("plan", "default"):
            for constants in (rc, _rc()):
                got = native_profile.apply_execution_profile(policy, profile=profile, rc=constants,
                                                             roles=CONVENTIONAL_TOOL_ROLES)
                want = pin_profile.apply_execution_profile(policy, profile=profile, rc=constants,
                                                           roles=CONVENTIONAL_TOOL_ROLES)
                assert got == want
        assert native_profile.apply_execution_profile(policy, profile="plan", rc=rc) == \
            pin_profile.apply_execution_profile(policy, profile="plan", rc=rc)
    for name in ("Write", "Read", "Glob"):
        for profile in ("plan", "x"):
            assert native_profile.plan_forbids(name, profile=profile, rc=rc) == \
                pin_profile.plan_forbids(name, profile=profile, rc=rc)
    assert native_profile.parse_csv_names(" a, b ,,c") == pin_profile.parse_csv_names(" a, b ,,c")
    assert isinstance(native_profile.parse_csv_names("a"), frozenset)
    assert native_profile.write_class(CONVENTIONAL_TOOL_ROLES) == pin_profile.write_class(CONVENTIONAL_TOOL_ROLES)
