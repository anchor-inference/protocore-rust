# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What ``resume_from_snapshot`` reads of the mapping it is handed.

The reference reads the payload's own fields and ignores every other key,
whatever it holds. The wheel converts only the payload's fields, so an
unknown key holding ``object()`` or a value nested past any stack resumes as
on the pin. What it converts is held to an input budget (depth, values,
characters of text; ``PROTOCORE_SNAPSHOT_MAX_*``): past it the resume is a
``ValueError`` naming the field and the variable, and nothing changed.
"""
from __future__ import annotations

import asyncio
import subprocess
import sys
import textwrap
from pathlib import Path
from typing import Any

import pytest

sys.path.insert(0, str(Path(__file__).parent))
import test_resume_counter_range_probe as probe  # noqa: E402

sys.path.remove(str(Path(__file__).parent))


def _timeless(snapshot: dict[str, Any]) -> dict[str, Any]:
    snapshot = dict(snapshot)
    snapshot.pop("run_deadline_elapsed_seconds", None)
    return snapshot


def _resumed(snapshot: dict[str, Any]) -> dict[str, Any]:
    engine = probe._engine()
    asyncio.run(engine.resume_from_snapshot(snapshot))
    return _timeless(engine.snapshot())


def test_an_unknown_field_is_ignored_whatever_it_holds() -> None:
    base = probe._base()
    expected = _resumed(dict(base))
    for value in (object(), {"value": 1}, {1, 2}, lambda: None, 10**400):
        snapshot = dict(base)
        snapshot["future_extension"] = value
        assert _resumed(snapshot) == expected, value
    # A key that is not text is not one of the payload's either.
    snapshot = dict(base)
    snapshot[("not", "text")] = object()
    assert _resumed(snapshot) == expected


def test_making_the_coroutine_does_not_read_an_unknown_field() -> None:
    snapshot = probe._base()
    snapshot["future_extension"] = object()
    coroutine = probe._engine().resume_from_snapshot(snapshot)
    coroutine.close()


def _child(code: str, **env: str) -> subprocess.CompletedProcess[str]:
    import os

    script = textwrap.dedent(
        f"""
        import asyncio, sys
        sys.path.insert(0, {str(Path(__file__).parent)!r})
        import test_resume_counter_range_probe as probe
        snapshot = probe._base()
        deep = 1
        for _ in range(100_000):
            deep = [deep]
        """
    ) + textwrap.dedent(code)
    return subprocess.run(
        [sys.executable, "-P", "-c", script],
        capture_output=True, text=True, env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1", **env},
    )


def test_an_unknown_field_nested_past_any_stack_is_ignored() -> None:
    out = _child(
        """
        snapshot["future_extension"] = deep
        asyncio.run(probe._engine().resume_from_snapshot(snapshot))
        print("resumed")
        """
    )
    assert out.returncode == 0, (out.returncode, out.stderr[-2000:])
    assert out.stdout.strip() == "resumed"


def test_a_field_nested_past_the_budget_is_refused_and_changes_nothing() -> None:
    out = _child(
        """
        snapshot["compaction"]["deep"] = deep
        engine = probe._engine()
        before = engine.snapshot()
        try:
            asyncio.run(engine.resume_from_snapshot(snapshot))
        except ValueError as exc:
            print(type(exc).__name__, exc)
        after = engine.snapshot()
        before.pop("run_deadline_elapsed_seconds"); after.pop("run_deadline_elapsed_seconds")
        print("unchanged", after == before)
        """
    )
    assert out.returncode == 0, (out.returncode, out.stderr[-2000:])
    assert out.stdout.splitlines() == [
        "ValueError the snapshot is refused: field 'compaction' nests deeper than 256 levels "
        "(the limit is set by PROTOCORE_SNAPSHOT_MAX_DEPTH)",
        "unchanged True",
    ]


def test_a_payload_an_engine_writes_resumes_within_the_default_budget() -> None:
    # Metadata at the models' own limit, five levels below the payload.
    deep: Any = 1
    for _ in range(199):
        deep = [deep]
    snapshot = probe._base()
    message = {"role": "user", "content_blocks": [{"type": "text", "text": "x"}], "metadata": {"d": deep}}
    snapshot["history"] = [message]
    engine = probe._engine()
    asyncio.run(engine.resume_from_snapshot(snapshot))
    assert len(engine.history) == 1


@pytest.mark.parametrize(
    ("variable", "limit", "message"),
    [
        ("PROTOCORE_SNAPSHOT_MAX_DEPTH", "3", "nests deeper than 3 levels"),
        ("PROTOCORE_SNAPSHOT_MAX_VALUES", "50", "brings the snapshot past 50 values"),
        ("PROTOCORE_SNAPSHOT_MAX_TEXT", "1000", "brings the snapshot past 1000 characters of text"),
    ],
)
def test_each_limit_is_set_by_its_variable(
    monkeypatch: pytest.MonkeyPatch, variable: str, limit: str, message: str
) -> None:
    snapshot = probe._base()
    snapshot["history"] = [
        {"role": "user", "content_blocks": [{"type": "text", "text": "x" * 2000}], "metadata": {}}
    ] * 10
    engine = probe._engine()
    before = _timeless(engine.snapshot())
    monkeypatch.setenv(variable, limit)
    with pytest.raises(ValueError, match=rf"{message} \(the limit is set by {variable}\)"):
        asyncio.run(engine.resume_from_snapshot(snapshot))
    assert _timeless(engine.snapshot()) == before
    monkeypatch.delenv(variable)
    asyncio.run(engine.resume_from_snapshot(snapshot))
    assert len(engine.history) == 10


def test_a_limit_that_is_not_a_number_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("PROTOCORE_SNAPSHOT_MAX_TEXT", "lots")
    with pytest.raises(ValueError, match="PROTOCORE_SNAPSHOT_MAX_TEXT='lots' is not a whole number"):
        asyncio.run(probe._engine().resume_from_snapshot(probe._base()))
