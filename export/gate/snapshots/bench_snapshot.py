#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What reading a snapshot back costs: ``migrate_snapshot`` on the pin and on the wheel.

Run with the interpreter of the implementation it measures:

    target/gate/venv-reference/bin/python export/gate/snapshots/bench_snapshot.py
    target/gate/venv-wheel/bin/python export/gate/snapshots/bench_snapshot.py

The payload is the engine snapshot of ``bench/turn_bench.py``'s snapshot
scenario: the pin's ``engine.snapshot()`` of an engine with 3 000 messages
(about 400 characters each, metadata with a nested dict), taken once on the
reference and kept as JSON on first use
(``target/bench-snapshot-payload.json``); every third message carries a tool
result. Measured (median and p95 of ``--repeat`` runs after one warm-up):

* ``migrate v11``: the payload as written (what every resume reads);
* ``migrate v10``: stamped version 10, so ``_v10_to_v11`` rebuilds every
  message holding a tool result;
* ``migrate v1``: without the version field, so the whole chain runs.

On the reference it also measures, for scale, ``engine.snapshot()`` itself
and the part of it that is ``[m.model_dump(mode="json") for m in history]``
(the serialisation of the history, which the types area's messages own).
"""

from __future__ import annotations

import argparse
import copy
import json
import platform
import statistics
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
PAYLOAD = ROOT / "target" / "bench-snapshot-payload.json"
HISTORY = 3_000
RESULT_EVERY = 3


def _is_wheel() -> bool:
    try:
        import protocore._rs  # noqa: F401, PLC0415
    except ImportError:
        return False
    return True


def _reference_engine():
    sys.path.insert(0, str(ROOT / "bench"))
    import turn_bench  # noqa: PLC0415

    api = turn_bench._api()
    engine, _ = turn_bench._engine(api, HISTORY)
    return engine


def _payload() -> dict:
    if PAYLOAD.exists():
        return json.loads(PAYLOAD.read_text(encoding="utf-8"))
    if _is_wheel():
        raise SystemExit(f"{PAYLOAD.name} is missing: run this script with the reference first")
    snapshot = _reference_engine().snapshot()
    for index, message in enumerate(snapshot["history"]):
        if index % RESULT_EVERY == 0:
            message["role"] = "tool"
            message["content_blocks"] = [{"kind": "tool_result", "tool_call_id": f"c{index}",
                                          "content": "r" * 200, "canonical_ref": None,
                                          "path": None, "images": []}]
    PAYLOAD.write_text(json.dumps(snapshot), encoding="utf-8")
    return snapshot


def _measure(call, repeat: int) -> tuple[float, float]:
    call()
    samples = []
    for _ in range(repeat):
        started = time.perf_counter()
        call()
        samples.append((time.perf_counter() - started) * 1e3)
    samples.sort()
    return statistics.median(samples), samples[max(0, round(0.95 * len(samples)) - 1)]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repeat", type=int, default=21)
    args = parser.parse_args()
    from protocore.contracts.snapshot import migrate_snapshot  # noqa: PLC0415

    impl = "wheel" if _is_wheel() else "reference"
    payload = _payload()
    v10 = {**payload, "schema_version": 10}
    for message in v10["history"]:
        for block in message["content_blocks"]:
            block.pop("images", None)
    v1 = copy.deepcopy(v10)
    del v1["schema_version"]
    print(f"impl={impl} python={platform.python_version()} history={len(payload['history'])} "
          f"repeat={args.repeat} payload_json={len(json.dumps(payload))} bytes")
    rows = [
        ("migrate v11", lambda: migrate_snapshot(payload)),
        ("migrate v10", lambda: migrate_snapshot(v10)),
        ("migrate v1", lambda: migrate_snapshot(v1)),
    ]
    if impl == "reference":
        engine = _reference_engine()
        rows.append(("engine.snapshot()", engine.snapshot))
        rows.append(("history model_dump", lambda: [m.model_dump(mode="json") for m in engine.history]))
    for name, call in rows:
        median, p95 = _measure(call, args.repeat)
        print(f"  {impl:<9} {name:<22} median={median:9.3f} ms  p95={p95:9.3f} ms")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
