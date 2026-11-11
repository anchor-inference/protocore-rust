#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The core policy set of the turn, recorded on the pinned package.

Run with the interpreter of the pinned upstream package; it writes
``export/gate/golden/core_policy_set.jsonl``, which
``crates/protocore/tests/integration_core_policy_set.rs`` compares with the
crate's copy of the set (``runtime::query::policies::PIN_CORE_SET``):

    python export/gate/golden_cases/core_policy_set.py --out export/gate/golden/core_policy_set.jsonl
    python export/gate/golden_cases/core_policy_set.py --check

One JSON object per line, in the order the core consults them:
``{"name", "line", "coordinates"}`` - the policy's name, the line of
``runtime/query.py`` its constructor stands on inside ``_CORE_TURN_POLICIES``
and its coordinates, sorted. A policy the pin adds to its set appears here,
and the crate's test fails until the native set builds it or refuses it.
"""
from __future__ import annotations

import argparse
import inspect
import json
import sys
from pathlib import Path

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/core_policy_set.py", "core_policy_set.jsonl",
                           ["--out", "{out}"], to_file=True))

from protocore.runtime import query

OUT = Path(__file__).resolve().parents[1] / "golden" / "core_policy_set.jsonl"


def rows() -> list[dict]:
    source = inspect.getsource(query).splitlines(keepends=True)
    start = next(i for i, text in enumerate(source) if text.startswith("_CORE_TURN_POLICIES"))
    out = []
    for policy in query._CORE_TURN_POLICIES.policies:
        opener = f"        {type(policy).__name__}("
        at = next(i for i in range(start, len(source)) if source[i].startswith(opener))
        out.append({
            "name": policy.name,
            "line": at + 1,
            "coordinates": sorted(c.value for c in policy.coordinates),
        })
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args()
    text = "".join(json.dumps(row, sort_keys=True) + "\n" for row in rows())
    args.out.write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
