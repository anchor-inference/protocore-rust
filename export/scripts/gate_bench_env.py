#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The two venvs ``bench/bench_gate.py`` runs on, without running the upstream suite.

    GATE_WHEELS_FROM=<dir> gate_bench_env.py   # then: GATE_STEPS=bench scripts/gate.sh

``scripts/gate.sh`` runs the benchmark after its upstream step, on the venvs
that step leaves (``target/gate/venv-wheel``: the gate's wheel; ``target/gate/
venv-reference``: the pinned package from the pinned checkout). The CI runs the
benchmark as a job of its own, on the wheel its ``wheels`` job built for the
commit: this script makes the same two venvs the same way the runner does
(``run_upstream_tests._make_venv`` from ``export/gate/requirements.lock`` on
``reference_env.toml``'s ``python``), the wheel's from the wheel
``GATE_WHEELS_FROM`` names - checked to be this commit's, as the runner checks it.
Exit 0 when both are made; anything else is a failure with the reason.
"""
from __future__ import annotations

import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import run_upstream_tests as runner  # noqa: E402
from _upstream import pinned_tree, require_held, tree_commit  # noqa: E402


def main() -> int:
    if not os.environ.get(runner.WHEELS_FROM_ENV):
        print(f"gate_bench_env: {runner.WHEELS_FROM_ENV} is not set; scripts/gate.sh's upstream step makes these "
              "venvs itself")
        return 1
    os.environ["PYTHONDONTWRITEBYTECODE"] = "1"
    env_spec = runner._environment()
    root = pinned_tree()
    require_held(root)
    sha = tree_commit(root)
    wheel, how = runner._given_wheels()["gate"]
    gate_dir = runner.REPO_ROOT / "target" / "gate"
    wheel_py = runner._make_venv(gate_dir / "venv-wheel", env_spec["python"], [str(wheel)])
    ref_py = runner._ensure_reference_venv(gate_dir / "venv-reference", root, sha, env_spec)
    print(f"gate_bench_env: wheel venv {wheel_py} ({wheel.name}, {how})")
    print(f"gate_bench_env: reference venv {ref_py} (pin {sha[:12]}, python {env_spec['python']})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
