# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""One behaviour for the snapshot decoder: the wheel's Python, the extension's chain, the pin.

``protocore.contracts.snapshot`` in the wheel is the pin's file, so a host can
load it on its own; the extension keeps the crate's chain in
``protocore._rs.contracts.snapshot``. Every input below goes through
``migrate_snapshot`` of both and of the installed pin (the reference
interpreter, ``PROTOCORE_REFERENCE_PYTHON``), and every answer - the migrated
payload by the SHA-256 of its compact JSON (values and key order), or the
refusal by class and message - must be the same three times. The inputs:

* every case of the golden chain (``export/gate/golden/snapshot.jsonl``):
  the corpus payloads, each engine snapshot brought back to the shape of
  every older version and stamped with it, and the hand-written refusals;
* every engine snapshot of the golden ``resume_snapshot`` corpus
  (``export/gate/golden/resume_snapshot.jsonl``) as it is, brought back to
  each older version's shape, stamped with each older version, and damaged
  (a version the build does not read, a version that is not an integer, a
  version-5 run waiting on nothing).

The same resume inputs then go through ``QueryEngine.resume_from_snapshot``
on the wheel and on the pin, each on an engine built as the golden case
builds it; the resumed engine's ``snapshot()`` (or the refusal) must be the
same, and every refusal on the wheel is the class
``protocore.contracts.snapshot.SnapshotSchemaError`` itself, the class a host
names in its ``except``.
"""
from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

import protocore.contracts.snapshot as wheel
from protocore._rs.contracts import snapshot as native

ROOT = Path(__file__).resolve().parents[3]
GOLDEN_CASES = ROOT / "export" / "gate" / "golden_cases"
CHAIN = ROOT / "export" / "gate" / "golden" / "snapshot.jsonl"
RESUME = ROOT / "export" / "gate" / "golden" / "resume_snapshot.jsonl"
CORPUS = ROOT / "export" / "gate" / "snapshots" / "corpus.jsonl"


def _golden_chain_module() -> Any:
    spec = importlib.util.spec_from_file_location("_golden_snapshot_cases", GOLDEN_CASES / "snapshot.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


cases = _golden_chain_module()


def _reference_python() -> str:
    found = os.environ.get("PROTOCORE_REFERENCE_PYTHON") or str(
        ROOT / "target" / "gate" / "venv-reference" / "bin" / "python")
    if not Path(found).is_file():
        pytest.skip(f"the pin's interpreter is not at {found}; set PROTOCORE_REFERENCE_PYTHON")
    return found


# ---- the inputs -------------------------------------------------------------


def _chain_inputs() -> list[tuple[str, Any]]:
    rows = [json.loads(line)["payload"] for line in CORPUS.read_text(encoding="utf-8").splitlines()]
    out = []
    for line in CHAIN.read_text(encoding="utf-8").splitlines():
        case = json.loads(line)
        base = case["input"] if "input" in case else rows[case["row"]]
        out.append((f"chain:{case['case']}", cases.apply_ops(base, case["ops"])))
    return out


def _resume_cases() -> list[dict]:
    return [json.loads(line) for line in RESUME.read_text(encoding="utf-8").splitlines()]


def _resume_inputs() -> list[tuple[str, str, Any]]:
    """(case name, input name, payload) for every resume case at every version and damaged."""
    out = []
    for case in _resume_cases():
        payload = case["snapshot"]
        name = case["name"]
        out.append((name, "v11", copy.deepcopy(payload)))
        for version in range(10, 0, -1):
            out.append((name, f"shape_v{version}", cases.apply_ops(payload, cases.downcast(payload, version))))
        out.append((name, "stamped_versionless", cases.apply_ops(payload, [["remove", ["schema_version"]]])))
        for version in range(1, 11):
            out.append((name, f"stamped_v{version}",
                        cases.apply_ops(payload, [["set", ["schema_version"], version]])))
        for label, value in (("newer", 12), ("zero", 0), ("true", True), ("text", "11"), ("float", 11.0)):
            out.append((name, f"damaged_{label}", cases.apply_ops(payload, [["set", ["schema_version"], value]])))
        waiting = cases.apply_ops(payload, cases.downcast(payload, 5))
        waiting.update(state="awaiting", pending_approval_tool_call_id=None)
        out.append((name, "damaged_v5_waits_on_nothing", waiting))
    return out


def _all_inputs() -> list[tuple[str, Any]]:
    return _chain_inputs() + [(f"resume:{c}:{i}", p) for c, i, p in _resume_inputs()]


# ---- answers ----------------------------------------------------------------


def _digest(value: Any) -> str:
    return hashlib.sha256(cases.compact(value).encode()).hexdigest()


def _migrated(migrate: Any, payload: Any) -> list:
    before = cases.compact(payload)
    try:
        answer = ["ok", _digest(migrate(payload))]
    except Exception as error:  # noqa: BLE001 - the refusal is the answer
        answer = ["raised", type(error).__name__, str(error)]
    assert cases.compact(payload) == before, "the input was changed"
    return answer


# The pin's answers, computed by the installed pin in its own interpreter.
_PIN_CHAIN = r"""
import hashlib, json, sys
from protocore.contracts.snapshot import migrate_snapshot
def compact(v):
    return json.dumps(v, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
out = []
for payload in json.load(sys.stdin):
    try:
        out.append(["ok", hashlib.sha256(compact(migrate_snapshot(payload)).encode()).hexdigest()])
    except Exception as error:
        out.append(["raised", type(error).__name__, str(error)])
print(json.dumps(out))
"""

# The resume of every input on an engine built as the golden case builds it;
# run by the wheel's interpreter and by the pin's, the same code.
# The clocks are the golden case's, set on the ``time`` module itself: the
# pin reads them there, and so does the extension (through Python).
_RESUME = r"""
import asyncio, hashlib, json, sys, time
sys.path.insert(0, sys.argv[1])
import resume_snapshot as golden
from protocore.contracts.snapshot import SnapshotSchemaError
from protocore.tests_support.adapters import InMemoryLLMProvider

class Clock:
    mono = golden.CLOCK["monotonic"]

clock = Clock()
time.monotonic = lambda: clock.mono
time.time = lambda: golden.CLOCK["time"]

async def one(case, payload):
    clock.mono = golden.CLOCK["monotonic"]
    engine = golden._build(case, InMemoryLLMProvider())
    try:
        await engine.resume_from_snapshot(payload)
    except Exception as error:
        exact = type(error) is SnapshotSchemaError
        return ["raised", type(error).__name__, str(error), exact]
    clock.mono = golden.CLOCK["later"]
    snap = golden._stable(engine.snapshot())
    text = json.dumps(snap, ensure_ascii=False, separators=(",", ":"), sort_keys=False)
    return ["ok", hashlib.sha256(text.encode()).hexdigest()]

async def main():
    out = []
    for case, payload in json.load(sys.stdin):
        out.append(await one(case, payload))
    print(json.dumps(out))

asyncio.run(main())
"""


def _run(python: str, code: str, stdin: Any, *args: str) -> Any:
    # ``python`` may be the reference's, run over the pinned checkout: no bytecode is written into it.
    child = subprocess.run([python, "-P", "-c", code, *args], input=json.dumps(stdin), capture_output=True,
                           text=True, cwd=str(ROOT), timeout=900, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert child.returncode == 0, child.stderr[-3000:]
    return json.loads(child.stdout)


# ---- the chain --------------------------------------------------------------


def test_python_native_and_pin_migrate_every_input_alike() -> None:
    inputs = _all_inputs()
    pin = _run(_reference_python(), _PIN_CHAIN, [payload for _, payload in inputs])
    assert len(pin) == len(inputs)
    differ = []
    refused = 0
    for (name, payload), theirs in zip(inputs, pin, strict=True):
        ours = _migrated(wheel.migrate_snapshot, payload)
        built = _migrated(native.migrate_snapshot, payload)
        if not (ours == built == theirs):
            differ.append(f"{name}: python {ours} native {built} pin {theirs}")
        refused += theirs[0] == "raised"
    assert not differ, f"{len(differ)} of {len(inputs)} inputs differ:\n" + "\n".join(differ[:20])
    assert len(inputs) > 1_900 and refused > 100


def test_every_refusal_of_either_chain_is_the_modules_class() -> None:
    refused = 0
    for name, payload in _all_inputs():
        for migrate in (wheel.migrate_snapshot, native.migrate_snapshot):
            try:
                migrate(payload)
            except Exception as error:  # noqa: BLE001 - the class is the point
                if type(error).__name__ == "SnapshotSchemaError":
                    assert type(error) is wheel.SnapshotSchemaError, name
                    refused += 1
    assert refused > 200


def test_the_native_chain_is_the_extensions_own() -> None:
    """``protocore._rs.contracts.snapshot`` runs the crate's chain, not the facade's Python."""
    assert type(native.UPCASTERS) is native.UpcasterRegistry
    assert native.UpcasterRegistry is not wheel.UpcasterRegistry
    assert native.UpcasterRegistry.__module__ == "protocore._rs.contracts.snapshot"
    assert native.migrate_snapshot.__module__ == "protocore._rs.contracts.snapshot"
    assert type(native.migrate_snapshot).__name__ == "builtin_function_or_method"
    assert native.UPCASTERS._steps[5] is native._v5_to_v6
    with pytest.raises(wheel.SnapshotSchemaError, match="newer build") as caught:
        native.migrate_snapshot({"schema_version": 99})
    assert type(caught.value) is wheel.SnapshotSchemaError


# ---- the resume -------------------------------------------------------------


def test_resume_on_the_wheel_answers_as_on_the_pin_for_every_version_and_damage() -> None:
    by_name = {case["name"]: {k: v for k, v in case.items() if k != "snapshot"} for case in _resume_cases()}
    inputs = _resume_inputs()
    stdin = [[by_name[case], payload] for case, _, payload in inputs]
    ours = _run(sys.executable, _RESUME, stdin, str(GOLDEN_CASES))
    theirs = _run(_reference_python(), _RESUME, stdin, str(GOLDEN_CASES))
    differ = [f"{case}:{label}: wheel {a} pin {b}" for (case, label, _), a, b in zip(inputs, ours, theirs, strict=True)
              if a != b]
    assert not differ, f"{len(differ)} of {len(inputs)} resumes differ:\n" + "\n".join(differ[:20])
    refusals = [answer for answer in ours if answer[0] == "raised"]
    assert refusals, "no input was refused"
    assert all(answer[1] != "SnapshotSchemaError" or answer[3] for answer in refusals)
    assert sum(answer[1] == "SnapshotSchemaError" for answer in refusals) >= 4 * len(by_name)


@pytest.mark.parametrize(
    ("payload", "message"),
    [
        ({"schema_version": 99}, "newer build"),
        ({"schema_version": True}, "must be an integer"),
        ({"schema_version": 0}, "at least 1"),
        ({"schema_version": 5, "state": "awaiting", "pending_approval_tool_call_id": None}, "AWAITING"),
    ],
)
async def test_a_refused_resume_is_caught_by_the_modules_class(payload: dict, message: str) -> None:
    sys.path.insert(0, str(GOLDEN_CASES))
    try:
        import resume_snapshot as golden  # noqa: PLC0415
    finally:
        sys.path.remove(str(GOLDEN_CASES))
    from protocore.tests_support.adapters import InMemoryLLMProvider  # noqa: PLC0415

    engine = golden._build({}, InMemoryLLMProvider())
    before = engine.snapshot()
    try:
        await engine.resume_from_snapshot(payload)
    except wheel.SnapshotSchemaError as error:
        assert type(error) is wheel.SnapshotSchemaError
        assert message in str(error)
    else:
        pytest.fail("the resume was not refused")
    assert engine.snapshot() == before
