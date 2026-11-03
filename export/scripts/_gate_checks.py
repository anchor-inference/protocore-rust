#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Run the checks the areas add to the gate (``export/gate/gate.d/<area>.toml``).

``scripts/gate.sh`` is the gate area's; another area adds a check of its own
files with a fragment of its own, and edits nothing else::

    area = "<area>"            # the file's name, checked

    [[check]]
    name = "model_meta"        # unique across all fragments; names the log
    run = ["python3", "export/scripts/gen_model_meta.py", "--check"]

    [[check]]
    name = "rc_catalog"
    deferred = "why the check does not run yet, and whose port brings it back"

A check runs from the repository root with its output in
``<log dir>/<name>.log``; exit 0 is PASS, 3 is RED (honest: it waits for a
port that has not landed, and keeps the gate RED like a deferred check),
anything else FAIL. A deferred check
is listed and makes the gate RED, never PASS. Merging refuses a fragment whose
``area`` is not its file name, a check named twice, and a check with neither
or both of ``run`` and ``deferred``.

Prints one summary line per check in the form ``scripts/gate.sh`` prints its
own, and exits 0 when every check passes, 3 when the only thing short of a
pass is a deferred check, 1 otherwise.
"""
from __future__ import annotations

import argparse
import subprocess
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
FRAGMENTS = REPO_ROOT / "export" / "gate" / "gate.d"


def load() -> list[dict]:
    checks: list[dict] = []
    problems: list[str] = []
    seen: dict[str, str] = {}
    for fragment in sorted(FRAGMENTS.glob("*.toml")):
        data = tomllib.loads(fragment.read_text(encoding="utf-8"))
        if data.get("area") != fragment.stem:
            problems.append(f"{fragment.name}: area = {data.get('area')!r}, not {fragment.stem!r}")
            continue
        for check in data.get("check", []):
            name = check.get("name", "")
            if not name or not name.replace("_", "").isalnum():
                problems.append(f"{fragment.name}: a check needs a name of letters, digits and _: {check}")
                continue
            if name in seen:
                problems.append(f"check {name} is in both {seen[name]} and {fragment.stem}")
                continue
            if ("run" in check) == ("deferred" in check):
                problems.append(f"{fragment.name}: check {name} needs exactly one of run and deferred")
                continue
            if "run" in check and not (isinstance(check["run"], list) and check["run"]
                                       and all(isinstance(a, str) for a in check["run"])):
                problems.append(f"{fragment.name}: check {name}: run is a list of strings")
                continue
            seen[name] = fragment.stem
            checks.append({**check, "area": fragment.stem})
    if problems:
        for line in problems:
            print(f"{'gate.d':<16} FAIL ({line})")
        raise SystemExit(1)
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--log-dir", type=Path, required=True)
    args = parser.parse_args()
    args.log_dir.mkdir(parents=True, exist_ok=True)
    failed = deferred = False
    for check in load():
        name = check["name"]
        if "deferred" in check:
            print(f"{name:<16} DEFERRED ({' '.join(check['deferred'].split())}; area {check['area']})")
            deferred = True
            continue
        log = args.log_dir / f"{name}.log"
        with log.open("w", encoding="utf-8") as out:
            rc = subprocess.run(check["run"], cwd=REPO_ROOT, stdout=out, stderr=subprocess.STDOUT).returncode
        lines = [line for line in log.read_text(encoding="utf-8", errors="replace").splitlines() if line.strip()]
        last = (lines[-1] if lines else "(no output)")[:110]
        if rc == 0:
            print(f"{name:<16} PASS ({last})")
        elif rc == 3:
            # Honest, not broken: what the check waits for is a port that has
            # not landed (the check's last line says what).
            print(f"{name:<16} RED ({last}; area {check['area']})")
            deferred = True
        else:
            print(f"{name:<16} FAIL (exit {rc}: {last}; area {check['area']})")
            failed = True
        sys.stdout.flush()
    return 1 if failed else (3 if deferred else 0)


if __name__ == "__main__":
    raise SystemExit(main())
