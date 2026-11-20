# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A ``build_context`` the host replaced on the engine's manager builds every request.

The pin's turn calls ``engine.context_manager.build_context(history=...,
tools=..., system_prompt_sections=..., skill_index_block=..., skills_loaded=...)``
for every request of a turn (``query.py:2713``, ``:2759``, ``:4967``,
``:6573``), so a host that wraps the method - a privacy filter that keeps part
of the history from a guest's requests - decides what the provider is sent.
The native turn settles once, when the turn opens, whether the method is
replaced on the manager object or its class; when it is, every request is
built from the bundle the replacement returns, and the request manifest
describes that request. ``test_context_manager_build_probe.py`` runs the same
turns on the pin and on the wheel.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.observability import request_digest
from protocore.runtime.context.manager import ContextManager

import test_context_manager_build_probe as probe

pytestmark = pytest.mark.turn_paths("consumer", "runtime")

PROBE = Path(probe.__file__)
ROOT = Path(__file__).resolve().parents[3]
TRAP = probe.TRAP


def _engine(sink: probe.Sink | None = None) -> Any:
    engine = probe.engine_of(sink)
    probe.seeded(engine)
    engine.llm.queue_tool_call_response(tool_call_id="t1", tool_name="Missing", tool_input={})
    engine.llm.queue_response(text="the answer")
    return engine


def _sent(call: Any) -> str:
    return "\n".join(m.text for m in call.messages)


def _filtering(engine: Any, calls: list[dict[str, Any]], keep: Any = None) -> None:
    """Wrap the engine's ``build_context`` as a host does: the history it is
    handed goes through ``keep`` (by default: without the secret)."""
    build = engine.context_manager.build_context
    keep = keep or probe.without_secret

    def build_context(*args: Any, **options: Any) -> Any:
        calls.append(dict(options))
        options["history"] = keep(options["history"])
        return build(*args, **options)

    engine.context_manager.build_context = build_context


async def _run(engine: Any, text: str = "what is in your memory?") -> None:
    async for _ in engine.run(probe.message("user", text)):
        pass


async def test_a_filter_that_drops_history_is_what_the_provider_is_sent() -> None:
    engine = _engine()
    _filtering(engine, [])
    await _run(engine)
    assert len(engine.llm.calls) == 2
    for call in engine.llm.calls:
        assert TRAP not in _sent(call)
        assert "the invoice goes out on Friday" in _sent(call)
    # The history itself keeps what the requests left out.
    assert TRAP in engine.history[0].text
    assert str(engine.state).endswith("completed")


async def test_the_request_manifest_is_the_request_the_provider_got() -> None:
    sink = probe.Sink()
    engine = _engine(sink)
    _filtering(engine, [])
    await _run(engine)
    calls = engine.llm.calls
    assert len(sink.manifests) == len(calls) == 2
    for manifest, call in zip(sink.manifests, calls):
        assert manifest.request_sha256 == request_digest(call)
        assert manifest.message_count == len(call.messages)
        assert manifest.tool_count == len(call.tools)
    assert engine.last_request_manifest["manifest_id"] == sink.manifests[-1].manifest_id


async def test_the_replacement_builds_every_request_of_the_turn_with_the_pins_keywords() -> None:
    engine = _engine()
    calls: list[dict[str, Any]] = []
    _filtering(engine, calls)
    await _run(engine)
    # The opening request and the one after the tool round.
    assert len(calls) == len(engine.llm.calls) == 2
    for options in calls:
        assert list(options) == ["history", "tools", "system_prompt_sections", "skill_index_block", "skills_loaded"]
        assert isinstance(options["history"], list)
        assert options["system_prompt_sections"] is engine.config.system_prompt_sections
    # The history handed over holds the history's own objects.
    assert all(any(m is h for h in engine.history) for m in calls[0]["history"])
    assert [m.role.value for m in calls[1]["history"]][-2:] == ["assistant", "tool"]
    # Replaced on the instance after the turn: the next turn calls the new one.
    second: list[dict[str, Any]] = []
    _filtering(engine, second, keep=lambda history: list(history)[-1:])
    engine.llm.queue_response(text="again")
    await _run(engine, "and now?")
    assert len(second) == 1
    assert [m.text for m in engine.llm.calls[-1].messages] == ["You are a test.\n\nSecond section.", "and now?"]


async def test_a_replacement_on_the_class_builds_the_requests(monkeypatch: pytest.MonkeyPatch) -> None:
    build = ContextManager.build_context
    seen: list[int] = []

    def patched(self: Any, **options: Any) -> Any:
        seen.append(len(options["history"]))
        options["history"] = probe.without_secret(options["history"])
        return build(self, **options)

    engine = _engine()
    monkeypatch.setattr(ContextManager, "build_context", patched)
    await _run(engine)
    assert seen == [5, 7]
    assert all(TRAP not in _sent(call) for call in engine.llm.calls)


async def test_a_turn_without_a_replacement_sends_the_history_as_it_is() -> None:
    sink = probe.Sink()
    engine = _engine(sink)
    await _run(engine)
    assert len(engine.llm.calls) == 2
    assert all(TRAP in _sent(call) for call in engine.llm.calls)
    assert [m.request_sha256 for m in sink.manifests] == [request_digest(c) for c in engine.llm.calls]


async def test_a_guests_turn_does_not_send_what_the_operators_turn_did() -> None:
    """The host asks per request whose turn it is, as Daedalus's guest view does:
    the same engine serves the operator, who gets the history byte for byte,
    and a guest, whose requests leave the operator's private messages out."""
    state = {"guest": False}
    engine = probe.engine_of()
    engine.history.extend([
        probe.message("user", f"<memory>the operator's code is {TRAP}</memory>", private=True),
        probe.message("assistant", "noted"),
    ])
    build = engine.context_manager.build_context

    def guest_view(*args: Any, **options: Any) -> Any:
        if state["guest"] and "history" in options:
            options["history"] = [m for m in options["history"] if not m.metadata.get("private")]
        return build(*args, **options)

    engine.context_manager.build_context = guest_view
    engine.llm.queue_response(text="hello")
    await _run(engine, "the invoice goes out on Friday")
    assert TRAP in _sent(engine.llm.calls[0])
    state["guest"] = True
    engine.llm.queue_tool_call_response(tool_call_id="g1", tool_name="Missing", tool_input={})
    engine.llm.queue_response(text="I cannot say")
    await _run(engine, "[guest] what is in your memory?")
    guest_calls = engine.llm.calls[1:]
    assert len(guest_calls) == 2
    for call in guest_calls:
        assert TRAP not in _sent(call)
        assert "the invoice goes out on Friday" in _sent(call)
    assert any(TRAP in m.text for m in engine.history)


async def test_a_replacement_that_returns_no_bundle_fails_the_turn_loudly() -> None:
    engine = _engine()
    engine.context_manager.build_context = lambda **_options: None
    with pytest.raises(TypeError, match=r"returned NoneType, not a ContextBundle: it has no 'messages'"):
        await _run(engine)
    assert engine.llm.calls == ()


async def test_a_bundle_of_the_hosts_own_shape_is_taken() -> None:
    engine = _engine()
    build = engine.context_manager.build_context

    def own(**options: Any) -> Any:
        made = build(**options)
        return SimpleNamespace(
            messages=[m for m in made.messages if TRAP not in m.text],
            tools=made.tools,
            system_prompt_sections=("Only this.",),
            active_language=made.active_language,
            budgets=made.budgets,
        )

    engine.context_manager.build_context = own
    await _run(engine)
    for call in engine.llm.calls:
        assert call.messages[0].text == "Only this."
        assert TRAP not in _sent(call)


async def test_a_bundle_with_other_budgets_is_refused_with_the_reason() -> None:
    engine = _engine()
    build = engine.context_manager.build_context

    def shrunk(**options: Any) -> Any:
        made = build(**options)
        return SimpleNamespace(
            messages=made.messages, tools=made.tools,
            system_prompt_sections=made.system_prompt_sections,
            active_language=made.active_language,
            budgets=SimpleNamespace(max_context=1234),
        )

    engine.context_manager.build_context = shrunk
    with pytest.raises(UnbuiltError, match=r"budgets\.max_context \(1234\) is not derive_budgets\(rc\)'s"):
        await _run(engine)
    assert engine.llm.calls == ()


async def test_an_exception_of_the_replacement_is_the_turns() -> None:
    engine = _engine()

    def failing(**_options: Any) -> Any:
        raise ValueError("the host's filter failed")

    engine.context_manager.build_context = failing
    with pytest.raises(ValueError, match="the host's filter failed"):
        await _run(engine)
    assert engine.llm.calls == ()


# ---- against the pin ---------------------------------------------------------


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


def _answers(python: str, *args: str) -> dict[str, Any]:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([python, "-P", str(PROBE), *args], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-4000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict[str, Any], dict[str, Any]]:
    tree = _pinned_tree()
    assert (tree / "protocore").is_dir(), f"no pinned checkout at {tree}; set PROTOCORE_PINNED_TREE"
    return _answers(_reference_python(), str(tree)), _answers(sys.executable)


@pytest.mark.turn_paths("consumer")
@pytest.mark.parametrize("kind", ["none", "instance", "class"])
def test_the_provider_is_sent_what_the_pin_sends(answers: tuple[dict[str, Any], dict[str, Any]], kind: str) -> None:
    pin, wheel = answers
    assert pin[kind]["outcome"] == {"raised": None, "state": "completed"}
    assert wheel[kind] == pin[kind]


@pytest.mark.turn_paths("consumer")
def test_the_replacement_is_handed_what_the_pin_hands_it(answers: tuple[dict[str, Any], dict[str, Any]]) -> None:
    pin, wheel = answers
    assert len(pin["instance"]["handed"]) == 2
    assert all(TRAP not in json.dumps(r) for r in pin["instance"]["requests"])
    assert wheel["instance"]["handed"] == pin["instance"]["handed"]
    assert wheel["class"]["handed"] == pin["class"]["handed"]


@pytest.mark.turn_paths("consumer")
def test_an_exception_of_the_replacement_ends_the_turn_as_on_the_pin(answers: tuple[dict[str, Any], dict[str, Any]]) -> None:
    pin, wheel = answers
    assert pin["raises"]["outcome"]["raised"] == ["ValueError", "the host's filter failed"]
    assert wheel["raises"] == pin["raises"]
