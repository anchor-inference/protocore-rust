# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The datetime fields of the contract models against the pin, on a corpus of edge values.

``test_contracts_core_datetime_probe.py`` asks the pinned checkout and the
wheel the same questions about every model field declared ``datetime``
(``Message.created_at``, ``Event.created_at`` and the rest, found from the
models' ``model_fields``): text as a JSON document and as a Python ``str``,
unix times, Python ``datetime`` objects (naive, fixed offsets with seconds and
microseconds, ``ZoneInfo`` zones with ``fold``, subclasses), ``date``,
``time``, ``bytes``, ``Decimal`` and objects no field reads, given by
validation, keywords, assignment and ``model_copy``. Each answer records what
the field holds (type, ``isoformat()``, offset, ``tzinfo`` type and name,
``fold``, identity), its python-mode and JSON-mode dumps, ``model_dump_json``,
what a pickle, a copy and a validation of the dump read back, and the type,
message and context of every validation error.

The wheel's answers must be the pin's, every one of them.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_contracts_core_datetime_probe.py")
ROOT = Path(__file__).resolve().parents[3]


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    fields = dict(
        line.split("=", 1) for line in (ROOT / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return ROOT / "export" / "pinned" / fields["commit"].strip()


def _reference_python() -> str:
    """The reference interpreter of the gate, when it is made; this one otherwise
    (the pinned tree first on its path either way)."""
    made = ROOT / "target" / "gate" / "venv-reference" / "bin" / "python"
    return os.environ.get("PROTOCORE_REFERENCE_PYTHON") or (str(made) if made.exists() else sys.executable)


def _answers(python: str, *args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


def test_the_corpus_is_asked(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    assert len(pin) > 7000
    targets = pin["targets"]
    assert {"Message", "Event", "Run", "MemoryRecord", "WorkspaceUnit", "AttemptRecord"} <= set(targets)
    refused = [k for k, v in pin.items() if isinstance(v, list) and v[:1] == ["raised"]]
    accepted = [k for k, v in pin.items() if isinstance(v, dict) and "holds" in v]
    assert len(refused) > 1000 and len(accepted) > 4000


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    differ = {key: (expected, wheel.get(key)) for key, expected in pin.items() if wheel.get(key) != expected}
    shown = dict(list(differ.items())[:5])
    assert not differ, f"{len(differ)} of {len(pin)} answers differ:\n" + json.dumps(shown, indent=1)[:6000]
