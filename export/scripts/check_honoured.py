#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The scan's ``HONOURED`` table is not a way round an exception.

``scan_monkeypatch.py`` counts a patch of a translated module's name as reached
(class ``port``, no exception needed) only for a target in ``HONOURED``, and
only while the binding's source carries the lookup that reads the name at the
moment of the build and a binding test that replaces the name and counts is
defined. This check holds the scan to that, for every entry:

* the real table classifies the target ``port``;
* with the lookup taken out of a copy of the binding's source, the target is
  ``native`` again;
* with the proof test taken out of a copy of its file, the target is
  ``native`` again;
* the proof test names the target's attribute, so it is a test of that name.

    check_honoured.py   # exit 0, or 1 with the entries that fail
"""
from __future__ import annotations

import re
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import scan_monkeypatch as scan  # noqa: E402
from _upstream import pinned_tree  # noqa: E402


def main() -> int:
    classifier = scan.Classifier(pinned_tree())
    problems: list[str] = []
    with tempfile.TemporaryDirectory() as tmp:
        for target, (source, needle, proof, test, why) in sorted(scan.HONOURED.items()):
            attribute = target.rsplit(".", 1)[-1]
            if scan._honoured(target) is None:
                problems.append(f"{target}: the real table does not honour it (lookup or proof test missing)")
                continue
            if classifier.classify(target)[0] != "port":
                problems.append(f"{target}: classified {classifier.classify(target)[0]}, not port")
            body = proof.read_text(encoding="utf-8")
            match = re.search(rf"^(?:async )?def {re.escape(test)}\(.*?(?=^(?:async )?def |\Z)", body, re.M | re.S)
            if match is None or attribute not in body[match.start():match.end()] + body[:match.start()]:
                problems.append(f"{target}: the proof test {test} does not concern {attribute}")
            # The lookup taken out of the binding.
            lookup = Path(tmp) / "binding.rs"
            lookup.write_text(source.read_text(encoding="utf-8").replace(needle, "removed_lookup"), encoding="utf-8")
            if scan._honoured(target, {target: (lookup, needle, proof, test, why)}) is not None:
                problems.append(f"{target}: still honoured with the lookup {needle!r} taken out of {source.name}")
            # The proof test taken out of its file.
            tests = Path(tmp) / "test_proof.py"
            tests.write_text(body.replace(f"def {test}(", "def renamed_away(").replace(f"async def renamed_away(", "async def renamed_away("), encoding="utf-8")
            if scan._honoured(target, {target: (source, needle, tests, test, why)}) is not None:
                problems.append(f"{target}: still honoured with the proof test {test} taken out of {proof.name}")
            # And the scan as a whole: class native with the real table emptied of the entry.
            without = {k: v for k, v in scan.HONOURED.items() if k != target}
            saved, scan.HONOURED = scan.HONOURED, without
            try:
                if classifier.classify(target)[0] != "native":
                    problems.append(f"{target}: not native with no HONOURED entry ({classifier.classify(target)[0]})")
            finally:
                scan.HONOURED = saved
        # The resume's clock: believed only with the switch and its test in place.
        source, needle, proof, test = scan.RESUME_HOST_CLOCK
        if not scan._resume_reads_host_clock():
            problems.append("resume clock: the real binding does not hold the switch or its test")
        lookup = Path(tmp) / "resume.rs"
        lookup.write_text(source.read_text(encoding="utf-8").replace(needle, "removed_lookup"), encoding="utf-8")
        if scan._resume_reads_host_clock((lookup, needle, proof, test)):
            problems.append(f"resume clock: still believed with {needle!r} taken out of {source.name}")
        tests = Path(tmp) / "test_resume_clock.py"
        tests.write_text(proof.read_text(encoding="utf-8").replace(f"def {test}(", "def renamed_away("),
                         encoding="utf-8")
        if scan._resume_reads_host_clock((source, needle, tests, test)):
            problems.append(f"resume clock: still believed with {test} taken out of {proof.name}")
    for line in problems:
        print(f"FAIL  {line}")
    print(f"honoured: {len(scan.HONOURED)} targets, {len(problems)} problems")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
