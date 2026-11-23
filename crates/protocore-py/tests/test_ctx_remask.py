# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The seeded-turn re-mask against the pin.

``test_ctx_remask_probe.py`` asks the same questions of the pinned checkout,
on the reference interpreter, and of the wheel: ``is_seeded_full``,
``_masked_form``, ``remask_surplus_tokens``, ``remask_seeded_turns`` at
several targets, the tier-1 gate and tier 1, and a manager's pass over a
history that starts with a seed's newest full turn, plus a masked form that
does not validate: the class and the text of the error, the history it
leaves behind, also inside a turn's own compaction pass. Every answer must be
the pin's. Then what the facade exports: the names of
``protocore.runtime.context.compaction`` are the extension's, and
``RemaskResult`` is the pin's dataclass; and a native message is looked at
without a dump.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_ctx_remask_probe.py")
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
    assert sorted(wheel) == sorted(pin)
    for case in pin:
        assert wheel[case] == pin[case], case


def test_the_cases_exercise_the_remask(answers: tuple[dict, dict]) -> None:
    pin, _ = answers
    assert pin["surplus"] > 5_000
    assert pin["remask[None]"]["result"]["messages_removed"] == 1
    assert 0 < pin["remask[500]"]["result"]["tagged_left"] < 5
    assert pin["pass[8000]"]["tier1"][1] > 0
    assert pin["invalid[remask]"]["answer"] != "returned"
    for name in ("masked_form", "surplus", "remask", "tier1"):
        assert pin[f"invalid[{name}]"]["answer"]["text"].startswith("1 validation error for Message"), name
    # A manager's pass leaves the caller's list as the re-mask left it.
    assert pin["invalid[pass]"]["answer"]["raised"] == ["ValidationError", "ValueError"]
    assert pin["invalid[pass]"]["first_masked"]
    # Inside a turn's own compaction pass: the model's error, after the
    # message before the refused one was replaced.
    assert pin["invalid[engine]"]["answer"]["raised"] == ["ValidationError", "ValueError"]
    assert pin["invalid[engine]"]["answer"]["text"].startswith("1 validation error for Message")
    assert pin["invalid[engine]"]["first_masked"]


def test_the_facade_exports_the_extensions_names() -> None:
    import dataclasses

    import protocore._rs
    from protocore.runtime.context import compaction

    native = sys.modules["protocore._rs.runtime.context.compaction"]
    for name in ("is_seeded_full", "remask_seeded_turns", "remask_surplus_tokens", "_masked_form"):
        assert getattr(compaction, name) is getattr(native, name), name
    assert {"RemaskResult", "is_seeded_full", "remask_seeded_turns", "remask_surplus_tokens"} <= set(compaction.__all__)
    assert dataclasses.is_dataclass(compaction.RemaskResult)
    assert [f.name for f in dataclasses.fields(compaction.RemaskResult)] == [
        "tokens_freed", "messages_removed", "tagged_left", "messages_modified",
    ]
    assert protocore._rs is not None


def test_a_native_message_is_looked_at_without_a_dump() -> None:
    # `is_seeded_full` reads one metadata key and `_masked_form` one entry:
    # a native message is handed over as it is, not dumped to JSON and read
    # back, whatever its size.
    from protocore.contracts.types import SESSION_SEED_MASKED_FORM_METADATA_KEY, Message, MessageRole, TextBlock
    from protocore.runtime.context import compaction

    dumps: list[str] = []

    class Counted(Message):
        def model_dump(self, *args: object, **kwargs: object) -> dict:
            dumps.append(type(self).__name__)
            return super().model_dump(*args, **kwargs)

    form = Message(role=MessageRole.user, content_blocks=[TextBlock(text="question")]).model_dump(
        mode="json", exclude={"metadata", "created_at"}
    )
    tagged = Counted(
        role=MessageRole.user,
        content_blocks=[TextBlock(text="question " * 20_000)],
        metadata={SESSION_SEED_MASKED_FORM_METADATA_KEY: {"drop": False, "message": form}, "kept": 1},
    )
    plain = Counted(role=MessageRole.user, content_blocks=[TextBlock(text="plain")])
    assert compaction.is_seeded_full(tagged)
    assert not compaction.is_seeded_full(plain)
    masked = compaction._masked_form(tagged)
    assert [b.text for b in masked.content_blocks] == ["question"]
    assert masked.metadata == {"kept": 1}
    assert masked.created_at == tagged.created_at
    assert dumps == []
