# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The collections of an engine's ``compaction_state`` answer as the pin's ``set``, ``list`` and ``dict``.

On the pin ``engine.compaction_state`` is a dataclass whose
``summarised_turn_ids``, ``blob_refs_created`` and ``failed_anchor_keys`` are
a ``set``, a ``list`` and a ``dict`` the engine changes in place. Here each is
a live view over the crate's state. ``test_ctx_compaction_state_views_probe.py``
asks both the same questions (``isinstance`` against the builtins and the
abstract collections, every method and operator, the copies, a pickle,
``json.dumps``, a change in place reaching the engine); every answer of the
wheel is the pin's but the ones listed as the accepted deviation: ``type(x)``
is the view's class, so the C encoder of ``json`` takes neither view for a
``list`` or a ``dict`` (``docs/native.md``, "Deviations from the pin that are
accepted").
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

PROBE = Path(__file__).with_name("test_ctx_compaction_state_views_probe.py")

#: The answers that differ by the accepted deviation: the C encoder of `json`
#: checks the type itself.
DEVIATION = {"blob_refs_created:json", "failed_anchor_keys:json"}


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _answers(*args: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(str(tree)), _answers()


def test_the_probe_asks_the_same_questions_of_both(answers) -> None:
    pin, wheel = answers
    assert sorted(pin) == sorted(wheel)
    assert len(pin) >= 180


def test_every_answer_is_the_pin_s(answers) -> None:
    pin, wheel = answers
    assert {key: (pin[key], wheel[key]) for key in pin if key not in DEVIATION and wheel[key] != pin[key]} == {}


def test_isinstance_is_the_pin_s(answers) -> None:
    pin, wheel = answers
    for field, kind in (("summarised_turn_ids", "set"), ("blob_refs_created", "list"), ("failed_anchor_keys", "dict")):
        assert pin[f"{field}:isinstance:builtins.{kind}"] is True
        assert wheel[f"{field}:isinstance:builtins.{kind}"] is True


def test_the_deviation_is_loud_and_the_recipe_works() -> None:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m",
                                 rc=LoopConstants()),
        llm_provider=InMemoryLLMProvider(), tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(), hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(), blob_store=InMemoryBlobStore(),
    )
    state = engine.compaction_state
    state.blob_refs_created.append("ref")
    state.failed_anchor_keys["k"] = 2
    assert type(state.blob_refs_created) is not list
    with pytest.raises(TypeError, match="not JSON serializable"):
        json.dumps(state.failed_anchor_keys)
    assert json.dumps([list(state.blob_refs_created), dict(state.failed_anchor_keys)]) == '[["ref"], {"k": 2}]'
