# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A default ``model_rebuild`` changed reaches the subclasses Pydantic gives it to, and ``exclude_defaults`` measures it.

``test_types_model_rebuild_subclass_probe.py`` asks the same questions of the
pinned checkout, on the reference interpreter, and of the wheel: subclasses of
``LoopConstants`` and of ``HookResult`` made before a default was changed,
after it was changed and before the rebuild, and after the rebuild (with and
without fields of their own, one level deeper), what each constructor fills
in, what the class's fields and schema state, what a dump with
``exclude_defaults=True`` leaves out, and ``QueryEngineConfig()``'s ``rc``.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_types_model_rebuild_subclass_probe.py")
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


def test_every_answer_is_the_pins(answers: tuple[dict, dict]) -> None:
    pin, wheel = answers
    assert set(pin) == set(wheel)
    differ = {k: (pin[k], wheel[k]) for k in pin if pin[k] != wheel[k]}
    assert not differ, json.dumps(differ, indent=1)[:6000]


def test_the_probe_sees_the_subclasses_differ(answers: tuple[dict, dict]) -> None:
    # The comparison means something only if the pin's subclasses tell the
    # moments apart.
    pin, _ = answers
    assert pin["Early()"] == {"value": 1.0} and pin["Late()"] == {"value": 0.25}
    assert pin["Late() back"] == {"value": 0.25} and pin["LoopConstants() back"] == {"value": 1.0}
    assert pin["LateHook()"] == {"value": "changed"} and pin["EarlyHook()"] == {"value": ""}
    assert pin["QueryEngineConfig() rc"] == {"value": 0.25}


def test_a_dump_reaching_a_nested_model_with_a_rebuilt_default_is_refused() -> None:
    # The model dumped is measured against its own rebuilt defaults; a model
    # nested in it is measured against the catalog's, so the dump refuses
    # rather than leave the wrong fields out (docs/native.md, "Deviations
    # accepted").
    from protocore._rs import UnbuiltError
    from protocore.contracts.types import BlockVisibility, Message, MessageRole, TextBlock

    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="x")])
    shown = TextBlock.model_fields["visibility"]
    kept = shown.default
    shown.default = BlockVisibility.HIDDEN
    TextBlock.model_rebuild(force=True)
    try:
        with pytest.raises(UnbuiltError, match=r"holding a TextBlock after model_rebuild"):
            message.model_dump(exclude_defaults=True)
        assert message.model_dump()["content_blocks"][0]["text"] == "x"
    finally:
        shown.default = kept
        TextBlock.model_rebuild(force=True)
    assert "content_blocks" in message.model_dump(exclude_defaults=True)
