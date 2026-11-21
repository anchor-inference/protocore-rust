# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The snapshot chain of the wheel against the pin, on the host's own objects.

The golden file (``export/gate/golden/snapshot.jsonl``, recorded on the pin)
is replayed through the wheel's ``migrate_snapshot``: every output by the
SHA-256 of its compact JSON (values and key order), every refusal by type
and message, and every input checked to be left alone. What JSON cannot
carry - identity of the values handed on, ``int`` subclasses, huge
integers, ``dict`` subclasses, Python steps in a registry, a parked id UTF-8
cannot encode, a value with its own ``__eq__`` - is asked of the pin's own
module (loaded from the pinned checkout under a private name) and of the
wheel side by side. ``PROTOCORE_PINNED_TREE`` names the checkout (the gate
sets it).
"""
from __future__ import annotations

import copy
import enum
import hashlib
import importlib.util
import json
import os
import sys
from collections import OrderedDict
from pathlib import Path
from typing import Any

import pytest

import protocore.contracts.snapshot as wheel
from protocore._rs.contracts import snapshot as native

ROOT = Path(__file__).resolve().parents[3]
GOLDEN = ROOT / "export" / "gate" / "golden" / "snapshot.jsonl"
CORPUS = ROOT / "export" / "gate" / "snapshots" / "corpus.jsonl"


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _load_pin():
    name = "_pinned_contracts_snapshot"
    if name in sys.modules:
        return sys.modules[name]
    source = _pinned_tree() / "protocore" / "contracts" / "snapshot.py"
    assert source.is_file(), f"the pin's snapshot.py is not at {source}; set PROTOCORE_PINNED_TREE"
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


pin = _load_pin()


def _compact(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def _apply_ops(payload: Any, ops: list) -> Any:
    out = copy.deepcopy(payload)
    for op in ops:
        *parents, last = op[1]
        node = out
        for step in parents:
            node = node[step]
        if op[0] == "set":
            node[last] = copy.deepcopy(op[2])
        else:
            del node[last]
    return out


def _outcome(call, *args, **kwargs):
    try:
        return ("ok", call(*args, **kwargs))
    except Exception as exc:  # noqa: BLE001 - the comparison is the point
        return ("raised", type(exc).__name__, str(exc))


def _same(a: Any, b: Any) -> None:
    """Equal outcomes, and for values the same key order all the way down."""
    assert a[0] == b[0], (a, b)
    if a[0] == "ok":
        assert repr(a[1]) == repr(b[1])
        assert a[1] == b[1]
    else:
        assert a == b


# ---- the golden file --------------------------------------------------------


def test_every_golden_case_migrates_as_the_reference() -> None:
    corpus = [json.loads(line)["payload"] for line in CORPUS.read_text(encoding="utf-8").splitlines()]
    failures = []
    count = 0
    for line in GOLDEN.read_text(encoding="utf-8").splitlines():
        case = json.loads(line)
        base = case["input"] if "input" in case else corpus[case["row"]]
        given = _apply_ops(base, case["ops"])
        before = _compact(given)
        count += 1
        try:
            out = wheel.migrate_snapshot(given)
        except wheel.SnapshotSchemaError as error:
            expected = case.get("error")
            if expected is None or str(error) != expected["message"]:
                failures.append(f"{case['case']}: refused: {error}")
        else:
            digest = hashlib.sha256(_compact(out).encode()).hexdigest()
            if "error" in case or digest != case["sha256"]:
                failures.append(f"{case['case']}: {_compact(out)[:300]}")
        if _compact(given) != before:
            failures.append(f"{case['case']}: the input was changed")
    assert not failures, f"{len(failures)} of {count} cases differ:\n" + "\n".join(failures[:20])
    assert count > 1_000


def test_a_current_snapshot_comes_back_equal_ordered_and_sharing_its_values() -> None:
    """The common resume: a version-11 payload is ``dict(snapshot)``, a new
    mapping whose values are the payload's own objects."""
    for line in CORPUS.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        if row["kind"] != "engine":
            continue
        payload = row["payload"]
        out = wheel.migrate_snapshot(payload)
        assert out is not payload
        assert type(out) is dict
        assert list(out) == list(payload)
        assert _compact(out) == _compact(payload)
        assert all(out[key] is payload[key] for key in payload)


def test_values_a_step_does_not_rebuild_are_handed_on_as_the_same_objects() -> None:
    message = {"role": "user", "content_blocks": "not a list"}
    text = {"kind": "text", "text": "go"}
    result = {"kind": "tool_result", "content": "ok"}
    tool = {"role": "tool", "content_blocks": [text, result]}
    payload = {"schema_version": 10, "history": [message, tool], "compaction": {"a": 1}}
    ours = wheel.migrate_snapshot(payload)
    theirs = pin.migrate_snapshot(payload)
    for out in (ours, theirs):
        assert out["history"][0] is message
        assert out["history"][1] is not tool
        assert out["history"][1]["content_blocks"][0] is text
        assert out["history"][1]["content_blocks"][1] is not result
        assert out["compaction"] is payload["compaction"]
    assert _compact(ours) == _compact(theirs)


# ---- what JSON cannot carry -------------------------------------------------


class _Version(enum.IntEnum):
    FIVE = 5
    ELEVEN = 11


class _Tagged(dict):
    pass


class _Loud:
    def __eq__(self, other: object) -> bool:
        raise RuntimeError("compared")

    __hash__ = object.__hash__


class _Named:
    def __str__(self) -> str:
        return "named-by-str"


@pytest.mark.parametrize(
    "payload",
    [
        {"schema_version": _Version.FIVE, "pending_approval_tool_call_id": "c"},
        {"schema_version": _Version.ELEVEN},
        {"schema_version": 10**30},
        {"schema_version": -(10**30)},
        {"schema_version": 2**63},
        _Tagged(schema_version=4, history=[_Tagged(content_blocks=[_Tagged(kind="tool_result")])]),
        OrderedDict(schema_version=6, context_manager_pinned_tools=["a"]),
        {"schema_version": 5, "pending_approval_tool_call_id": "\ud800"},
        {"schema_version": 5, "pending_approval_tool_call_id": "c",
         "open_intents": [{"tool_call_id": _Loud()}]},
        {"schema_version": 5, "pending_approval_tool_call_id": "c",
         "open_intents": [{"tool_call_id": "c", "tool_name": _Named(), "state": _Loud()}]},
        {"schema_version": 5, "pending_approval_tool_call_id": "c",
         "open_intents": [{"tool_call_id": "c", "tool_name": ["é", {"k": (1, 2)}]}]},
        {"schema_version": 4, "history": [{"content_blocks": [{"kind": _Loud()}]}]},
        {"schema_version": 6, "context_manager_pinned_tools": [_Named(), "x"]},
        {"schema_version": 1, 3: "an int key", ("t",): "a tuple key"},
        {"schema_version": 3, "run_work_ledger": _Named()},
    ],
    ids=lambda payload: _compact({k if isinstance(k, str) else repr(k): repr(v) for k, v in payload.items()})[:60],
)
def test_host_values_migrate_as_the_reference(payload: dict) -> None:
    _same(_outcome(wheel.migrate_snapshot, payload), _outcome(pin.migrate_snapshot, payload))


@pytest.mark.parametrize(
    "payload",
    [{}, {"schema_version": _Version.FIVE}, {"schema_version": 10**30}, {"schema_version": True},
     {"schema_version": 0}, [], "x", _Tagged(schema_version=3)],
)
def test_read_schema_version_answers_as_the_reference(payload: Any) -> None:
    ours = _outcome(wheel.read_schema_version, payload)
    theirs = _outcome(pin.read_schema_version, payload)
    _same(ours, theirs)
    if ours[0] == "ok" and isinstance(payload, dict) and "schema_version" in payload:
        assert ours[1] is payload["schema_version"]


def test_the_refusal_is_the_facades_class() -> None:
    with pytest.raises(wheel.SnapshotSchemaError, match="newer build") as caught:
        wheel.migrate_snapshot({"schema_version": 99})
    assert isinstance(caught.value, ValueError)


# ---- registries -------------------------------------------------------------


def test_a_registry_of_python_steps_runs_as_the_reference() -> None:
    for module in (wheel, pin):
        registry = module.UpcasterRegistry(current_version=4)
        registry.register(1, lambda s: {**s, "trace": [*s.get("trace", []), "1"]})
        registry.register(2, lambda s: {"first": True, **s})
        registry.register(3, module._v3_to_v4)
        assert registry.current_version == 4
        out = registry.upgrade({"run_work_ledger": 1})
        assert list(out) == ["first", "trace", "schema_version", "run_scoped_state"]
        assert out["run_scoped_state"] == {"run_work_ledger": 1, "subagent_tree_budget": None}


def test_a_step_may_register_the_next_one_while_the_chain_runs() -> None:
    for module in (wheel, pin):
        registry = module.UpcasterRegistry(3)

        def first(snapshot, registry=registry):
            registry.register(2, lambda s: {**s, "late": True})
            return snapshot

        registry.register(1, first)
        assert registry.upgrade({})["late"] is True


@pytest.mark.parametrize("current, step", [(3, 0), (3, -1), (2, 2), (2, 3)])
def test_register_refuses_as_the_reference(current: int, step: int) -> None:
    _same(
        _outcome(wheel.UpcasterRegistry(current).register, step, lambda s: s),
        _outcome(pin.UpcasterRegistry(current).register, step, lambda s: s),
    )


def test_a_step_registered_twice_is_refused() -> None:
    registry = wheel.UpcasterRegistry(3)
    registry.register(1, lambda s: s)
    with pytest.raises(ValueError, match="already registered"):
        registry.register(1, lambda s: s)


def test_the_builds_chain_names_its_steps() -> None:
    steps = wheel.UPCASTERS._steps
    assert sorted(steps) == list(range(1, 11))
    assert steps[1] is wheel._v1_to_v2 and steps[10] is wheel._v10_to_v11
    assert wheel.UPCASTERS.current_version == wheel.SNAPSHOT_SCHEMA_VERSION == 11


def test_migrate_snapshot_reads_the_modules_upcasters_when_called(monkeypatch) -> None:
    seen = []

    class _Recording:
        def upgrade(self, snapshot):
            seen.append(snapshot)
            return {"recorded": True}

    monkeypatch.setattr(wheel, "UPCASTERS", _Recording())
    assert wheel.migrate_snapshot({"a": 1}) == {"recorded": True}
    assert wheel.migrate_snapshot({"a": 1}, registry=_Recording()) == {"recorded": True}
    assert len(seen) == 2


def test_a_builtin_step_called_directly_leaves_its_input_alone() -> None:
    payload = {"schema_version": 5, "pending_approval_tool_call_id": "c", "history": []}
    before = copy.deepcopy(payload)
    for name in ("_v1_to_v2", "_v3_to_v4", "_v5_to_v6", "_v6_to_v7", "_v8_to_v9", "_v10_to_v11"):
        ours = getattr(wheel, name)(payload)
        theirs = getattr(pin, name)(payload)
        assert repr(ours) == repr(theirs), name
        assert payload == before
    assert wheel._open_intent_for({"open_intents": [{"tool_call_id": "c"}]}, "c") == {"tool_call_id": "c"}


def test_a_step_called_directly_reads_any_mapping_as_the_reference() -> None:
    """The module's steps are the pin's: a list of pairs goes through ``dict()``.

    The extension's built-in steps refuse it (``TypeError``); they are only
    ever handed a ``dict`` by a chain, which reads the version of a mapping
    first."""
    _same(_outcome(wheel._v7_to_v8, [("a", 1)]), _outcome(pin._v7_to_v8, [("a", 1)]))
    assert wheel._v7_to_v8([("a", 1)]) == {"a": 1, "run_cause": None}
    with pytest.raises(TypeError, match="reads a dict, got list"):
        native._v7_to_v8([("a", 1)])


def test_the_modules_names_are_the_pins_python() -> None:
    """The wheel keeps the pin's file, so a host can load it on its own; the
    extension's chain stays in its own namespace."""
    for name in ("migrate_snapshot", "UpcasterRegistry", "UPCASTERS", "read_schema_version", "_v5_to_v6"):
        assert getattr(wheel, name) is not getattr(native, name), name
    assert type(wheel.migrate_snapshot).__name__ == "function"
    assert wheel.migrate_snapshot.__module__ == "protocore.contracts.snapshot"
    assert wheel.UpcasterRegistry.__module__ == "protocore.contracts.snapshot"
    assert type(wheel.UPCASTERS) is wheel.UpcasterRegistry
    assert native.UpcasterRegistry.__module__ == "protocore._rs.contracts.snapshot"
    assert Path(wheel.__file__).read_bytes() == (_pinned_tree() / "protocore" / "contracts" / "snapshot.py").read_bytes()
