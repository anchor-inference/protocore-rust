# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A field with a serialiser of its own is never dropped by ``exclude_defaults``.

``WorkspaceUnit.content`` has a ``field_serializer``; Pydantic does not measure
such a field against its default, on the model itself and in every model that
holds one (``WorkspaceHit.unit``, ``WorkspaceWriteOutcome.unit``). A native
model names those fields with ``serialized = [...]``, and the dump planner reads
them by model name at any depth. The pin and the wheel dump the same values.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import json, sys
    from datetime import datetime, timezone
    mode = sys.argv[1]
    if mode == "pin":
        sys.path.insert(0, sys.argv[2])
        from protocore.contracts.workspace import WorkspaceHit as Hit, WorkspaceUnit as Unit, WorkspaceWriteOutcome as Outcome
    else:
        from protocore import _rs
        Unit, Hit, Outcome = _rs._WorkspaceUnitProbe, _rs._WorkspaceHitProbe, _rs._WorkspaceWriteOutcomeProbe
    T = datetime(2026, 1, 1, tzinfo=timezone.utc)
    base = dict(id="u", tenant_id="t", scope="session", scope_key="k", path="p", size_bytes=0, sha256="x",
                created_at=T, updated_at=T)
    units = {"bare": Unit(**base), "text": Unit(**base, summary="s"), "meta": Unit(**base, metadata={"a": 1})}
    def show(value):
        return json.loads(json.dumps(value, default=lambda o: o.isoformat() if hasattr(o, "isoformat") else repr(o)))
    keywords = [
        {"exclude_defaults": True},
        {"exclude_defaults": True, "mode": "json"},
        {"exclude_defaults": True, "exclude_none": True},
        {"exclude_defaults": True, "exclude_unset": True},
        {"exclude_defaults": True, "exclude": {"sha256"}},
        {},
        {"mode": "json"},
    ]
    out = {}
    for ukey, unit in units.items():
        wrapped = {"unit": unit, "hit": Hit(unit=unit, score=0.5), "outcome": Outcome(unit=unit, decision="created")}
        for wkey, model in wrapped.items():
            for i, kw in enumerate(keywords):
                try:
                    out[f"{ukey}.{wkey}.{i}"] = show(model.model_dump(**kw))
                except Exception as error:
                    out[f"{ukey}.{wkey}.{i}"] = type(error).__name__ + ": " + str(error)[:200]
        try:
            out[f"{ukey}.json_text"] = json.loads(wrapped["hit"].model_dump_json(exclude_defaults=True))
        except Exception as error:
            out[f"{ukey}.json_text"] = type(error).__name__ + ": " + str(error)[:200]
    print(json.dumps(out))
    """
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _ask(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", SCRIPT, *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask("pin", str(_pinned_tree())), _ask("wheel")


def test_the_probe_asks_enough(answers) -> None:
    pin, _ = answers
    assert len(pin) >= 60  # 3 units x (3 models x 7 dumps + 1 text)
    assert pin["bare.unit.0"]["content"] is None


def test_every_dump_is_the_pins(answers) -> None:
    pin, wheel = answers
    wrong = {k: {"pin": pin[k], "wheel": wheel[k]} for k in pin if wheel.get(k) != pin[k]}
    assert not wrong, json.dumps(dict(list(wrong.items())[:6]), indent=1)[:5000]


@pytest.mark.parametrize("path", ["bare.hit.0", "bare.outcome.0"])
def test_the_nested_model_keeps_its_serialised_field(answers, path: str) -> None:
    _, wheel = answers
    assert "content" in wheel[path]["unit"]
