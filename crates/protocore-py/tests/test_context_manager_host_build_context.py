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
    """The host asks per request whose turn it is, as Daedalus's guest view does
    on every engine it builds for a session: the operator's turn gets the
    history byte for byte, a guest's turn over the same history leaves the
    operator's private messages out of every request."""
    state = {"guest": False}

    def guarded(history: list[Any]) -> Any:
        engine = probe.engine_of()
        engine.history.extend(history)
        build = engine.context_manager.build_context

        def guest_view(*args: Any, **options: Any) -> Any:
            if state["guest"] and "history" in options:
                options["history"] = [m for m in options["history"] if not m.metadata.get("private")]
            return build(*args, **options)

        engine.context_manager.build_context = guest_view
        return engine

    operator = guarded([
        probe.message("user", f"<memory>the operator's code is {TRAP}</memory>", private=True),
        probe.message("assistant", "noted"),
    ])
    operator.llm.queue_response(text="hello")
    await _run(operator, "the invoice goes out on Friday")
    assert TRAP in _sent(operator.llm.calls[0])
    state["guest"] = True
    guest = guarded(list(operator.history))
    guest.llm.queue_tool_call_response(tool_call_id="g1", tool_name="Missing", tool_input={})
    guest.llm.queue_response(text="I cannot say")
    await _run(guest, "[guest] what is in your memory?")
    assert len(guest.llm.calls) == 2
    for call in guest.llm.calls:
        assert TRAP not in _sent(call)
        assert "the invoice goes out on Friday" in _sent(call)
    assert any(TRAP in m.text for m in guest.history)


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


async def test_a_bundle_with_other_budgets_sizes_the_output_from_them() -> None:
    """The output budget is ``bundle.budgets.max_context * ratio``
    (``query.py:5072-5075``), whatever the engine's rc says."""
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
    await _run(engine)
    ratio = engine.config.rc.llm_output_max_tokens_ratio
    assert [call.max_tokens for call in engine.llm.calls] == [max(1, int(1234 * ratio))] * 2
    assert str(engine.state).endswith("completed")


async def test_the_output_budget_is_the_managers_window_not_the_engines() -> None:
    """A manager of the host's own with another window sizes the output, and
    a config replaced after the engine made its manager leaves the manager's
    window in place, as on the pin (``manager.py:335``)."""
    from dataclasses import replace

    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.tests_support.adapters import InMemoryBlobStore

    own = _engine()
    own.context_manager = ContextManager(
        rc=LoopConstants(model_context_window=200_000), blob_store=InMemoryBlobStore(), compaction_llm=own.llm,
    )
    await _run(own)
    ratio = own.config.rc.llm_output_max_tokens_ratio
    assert [call.max_tokens for call in own.llm.calls] == [int(200_000 * ratio)] * 2
    swapped = _engine()
    swapped.config = replace(swapped.config, rc=LoopConstants(model_context_window=300_000))
    _filtering(swapped, [])
    await _run(swapped)
    assert [call.max_tokens for call in swapped.llm.calls] == [int(1_000_000 * ratio)] * 2


async def test_a_surface_that_did_not_change_is_handed_as_the_same_objects() -> None:
    """The tool objects ``build_context`` is handed are made once per surface:
    the round after a tool call, and the next turn, are handed the objects
    the first round was."""
    from protocore import ToolContext, ToolResult, tool

    @tool(name="Read", description="Read a file.")
    async def read(context: ToolContext, path: str) -> ToolResult:
        return ToolResult(tool_call_id="x", content="text of " + path)

    engine = probe.engine_of(tools=(read(),))
    probe.seeded(engine)
    engine.llm.queue_tool_call_response(tool_call_id="t1", tool_name="Read", tool_input={"path": "a"})
    engine.llm.queue_response(text="the answer")
    calls: list[dict[str, Any]] = []
    _filtering(engine, calls)
    await _run(engine)
    assert len(calls) == 2
    first, second = calls[0]["tools"], calls[1]["tools"]
    assert [t.name for t in first] == ["Read"]
    assert all(a is b for a, b in zip(first, second, strict=True))
    assert [t.name for t in engine.llm.calls[1].tools] == ["Read"]
    engine.rearm()
    engine.llm.queue_response(text="again")
    await _run(engine, "and now?")
    assert len(calls) == 3
    assert all(a is b for a, b in zip(first, calls[2]["tools"], strict=True))


async def test_tools_the_replacement_adds_or_changes_are_what_the_request_advertises() -> None:
    from protocore.contracts.types import ToolDefinition

    engine = _engine()
    build = engine.context_manager.build_context
    extra = ToolDefinition(name="Extra", description="One more.", parameters={"type": "object", "properties": {}})

    def adding(**options: Any) -> Any:
        made = build(**options)
        return SimpleNamespace(
            messages=made.messages, tools=[*made.tools, extra],
            system_prompt_sections=made.system_prompt_sections,
            active_language=made.active_language, budgets=made.budgets,
        )

    engine.context_manager.build_context = adding
    await _run(engine)
    assert [[t.name for t in call.tools] for call in engine.llm.calls] == [["Extra"], ["Extra"]]
    assert engine.llm.calls[0].tools[0].description == "One more."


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


@pytest.mark.turn_paths("consumer")
@pytest.mark.parametrize("kind", probe.BUDGETS)
def test_the_output_budget_is_the_pins_when_the_bundles_budgets_are_not_the_engines(
    answers: tuple[dict[str, Any], dict[str, Any]], kind: str,
) -> None:
    pin, wheel = answers
    assert pin["budgets:" + kind]["outcome"] == {"raised": None, "state": "completed"}
    assert wheel["budgets:" + kind] == pin["budgets:" + kind]


@pytest.mark.turn_paths("consumer")
def test_a_deep_turn_rebuilds_its_context_from_the_surface_as_the_pin_does(
    answers: tuple[dict[str, Any], dict[str, Any]],
) -> None:
    pin, wheel = answers
    # The rebuild after the plan is handed the whole surface again, not what
    # the first bundle kept of it; the plan is asked over the bundle.
    assert [h["tools"] for h in pin["deep"]["handed"]] == [["Read", "Write"], ["Read", "Write"]]
    assert pin["deep"]["requests"][0]["messages"][0][1] == "Plan with care."
    assert wheel["deep"] == pin["deep"]
