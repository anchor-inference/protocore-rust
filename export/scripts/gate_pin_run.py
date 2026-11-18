#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Run files or nodes of the pinned test suite on an installed wheel, the way the gate runs them.

Some tests of the pin start a child interpreter (``sys.executable -c ...``)
and expect it to import the *installed* package. Run from the pinned checkout
in the usual way, that child puts its working directory - the pinned root,
which holds the pinned pure-Python ``protocore`` - first on ``sys.path`` and
imports the pin instead of the wheel;
``test_token_counting_parity.py::test_the_native_estimator_can_be_switched_off_from_the_environment``
then reads ``NATIVE_ACTIVE == False`` and fails (and a few others with it). The
gate avoids that with the child hook (``export/scripts/_gate_child.py``: a
``.pth`` in the venv that refuses any ``protocore`` but the venv's own and
reports what each child touched) and ``PYTHONSAFEPATH=1``. This script puts the
same hook and the same flag around an ad-hoc run:

    scripts/gate_binding_env.sh <wheel> target/binding-env
    export/scripts/gate_pin_run.py --venv target/binding-env \\
        tests/unit/runtime/test_token_counting_parity.py

The hook is installed for the run and taken out after it (its files, its
pointer and its reports), so the same venv still serves the binding's tests.
The pinned checkout is ``PROTOCORE_PINNED_TREE`` or the one ``export/UPSTREAM``
names. The exit status is 0 when every selected node passed (a node that was
skipped, failed or not collected counts as not passed), and the run prints
how many ran: a hook that is not there makes the child test fail, not skip.
"""
from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

import run_upstream_tests as gate  # noqa: E402


def _pinned() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    from _upstream import pinned_tree

    return pinned_tree()


def run(venv: Path, tests: list[str], root: Path, reports: Path | None = None) -> dict:
    """The gate plugin's summary of ``tests`` run in ``root`` on the wheel installed in ``venv``."""
    py = venv / "bin" / "python"
    env = gate._clean_env(venv)
    site = gate._site_packages(py, env)
    pointer = gate._install_child_hook(site, root, venv, reports=reports)
    try:
        return gate._pytest(py, {**env, "PYTHONSAFEPATH": "1"}, root, "wheel", tests,
                            {"site_packages": str(site), "pinned_root": str(root)}, name="pin-run")
    finally:
        pointer.unlink(missing_ok=True)
        (site / "_protocore_gate_child.pth").unlink(missing_ok=True)
        (site / "_protocore_gate_child.py").unlink(missing_ok=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--venv", type=Path, required=True, help="a venv with the wheel installed")
    parser.add_argument("tests", nargs="+", help="test files, directories or nodes, relative to the pinned root")
    args = parser.parse_args()
    root = _pinned()
    summary = run(args.venv.resolve(), args.tests, root)
    outcomes = summary["outcomes"]
    failed = {node: outcome for node, outcome in sorted(outcomes.items()) if outcome != "passed"}
    for node, outcome in failed.items():
        print(f"{outcome:8} {node}")
    print(f"pin run on the wheel: {len(outcomes) - len(failed)}/{len(outcomes)} nodes passed "
          f"({len(summary['collected'])} collected)")
    return 0 if outcomes and not failed else 1


if __name__ == "__main__":
    sys.exit(main())
