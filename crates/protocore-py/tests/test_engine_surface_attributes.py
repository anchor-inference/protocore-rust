# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Engine members read off the crate engine's state and the host's config,
on the wheel: the effective settings, the latest user message, the prompt
provider, the tool-name memo and the fitted request cap."""
from __future__ import annotations

import pytest

import protocore._rs as rs
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import Message, MessageRole, TextBlock
from protocore.prompts import bundled_prompt_provider
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemorySkillStore,
    InMemoryToolRegistry,
)


def _engine(**config: object) -> QueryEngine:
    return QueryEngine(
        config=QueryEngineConfig(
            run_id="r",
            tenant_id="t",
            account_id="a",
            session_id="s",
            model_name="m",
            tool_rules_mark_key="k",
            rc=LoopConstants(),
            **config,
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def _message(role: MessageRole, text: str) -> Message:
    return Message(role=role, content_blocks=[TextBlock(text=text)])


def test_thinking_is_the_live_choice_else_the_config_as_it_stands() -> None:
    engine = _engine(thinking_enabled=False)
    assert engine.effective_thinking_enabled is False
    object.__setattr__(engine.config, "thinking_enabled", True)
    assert engine.effective_thinking_enabled is True
    engine.apply_live_controls(thinking_enabled=False)
    assert engine.effective_thinking_enabled is False


def test_the_allowlist_is_none_until_the_config_declares_one() -> None:
    engine = _engine()
    assert engine.effective_subagent_tool_allowlist is None
    object.__setattr__(engine.config, "subagent_tool_allowlist", frozenset({"Read"}))
    allowed = engine.effective_subagent_tool_allowlist
    assert isinstance(allowed, frozenset)
    assert "Read" in allowed


def test_the_latest_user_message_is_the_tail_most_one_itself() -> None:
    engine = _engine()
    assert engine.latest_user_message is None
    first = _message(MessageRole.user, "first")
    last = _message(MessageRole.user, "last")
    engine.history.extend([first, _message(MessageRole.assistant, "a"), last])
    engine.history.append(_message(MessageRole.assistant, "b"))
    assert engine.latest_user_message is last


def test_the_prompt_provider_falls_back_to_the_bundled_one() -> None:
    engine = _engine()
    assert engine.prompt_provider is bundled_prompt_provider()


def test_proactive_compaction_is_not_suspended_on_a_new_engine() -> None:
    engine = _engine()
    assert engine.proactive_compaction_suspended is False
    engine._proactive_suspension_gates_left = 2
    assert engine.proactive_compaction_suspended is True


def test_a_remembered_tool_name_is_found_until_it_is_forgotten() -> None:
    engine = _engine()
    assert engine.tool_name_for("c1") == ""
    engine.remember_tool_name("c1", "Read")
    assert engine.tool_name_for("c1") == "Read"
    engine.forget_tool_name("c1")
    assert engine.tool_name_for("c1") == ""
    engine.forget_tool_name("c1")


def test_the_fitted_request_cap_is_the_engines_state() -> None:
    engine = _engine()
    assert engine._last_fitted_request_max_tokens is None
    engine._last_fitted_request_max_tokens = 512
    assert engine._last_fitted_request_max_tokens == 512
    engine.reset_recovery_state()
    assert engine._last_fitted_request_max_tokens is None
    engine._last_fitted_request_max_tokens = "many"
    assert engine._last_fitted_request_max_tokens == "many"
    with pytest.raises(rs.UnbuiltError, match="_last_fitted_request_max_tokens"):
        engine.reset_recovery_state()
    engine._last_fitted_request_max_tokens = 7
    assert engine._last_fitted_request_max_tokens == 7
    engine.reset_recovery_state()


def test_a_rearm_lets_go_of_the_task_that_drove_the_last_turn() -> None:
    from protocore.runtime.loop_state import LoopState

    engine = _engine()
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine._current_turn_task = object()
    engine.rearm()
    assert engine._current_turn_task is None


def test_a_rearm_lets_go_of_held_values_but_the_preserved_ones() -> None:
    from protocore.runtime.loop_state import LoopState

    engine = _engine()
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    started_over, kept = object(), object()
    engine._block_idx = started_over
    engine._live_model_name = kept
    with pytest.raises(rs.UnbuiltError, match="_block_idx"):
        engine.snapshot()
    engine.rearm()
    assert engine._block_idx == 0
    # `_live_model_name` is in the pin's preserved set: kept as it was, and
    # the engine is still not used while it is held.
    assert engine._live_model_name is kept
    with pytest.raises(rs.UnbuiltError, match="_live_model_name"):
        engine.snapshot()


def test_a_flag_slot_keeps_only_a_bool() -> None:
    engine = _engine()
    engine._terminal_call_forced = True
    marker = object()
    engine._terminal_call_forced = marker
    assert engine._terminal_call_forced is marker
    with pytest.raises(rs.UnbuiltError, match="_terminal_call_forced"):
        engine.snapshot()
    del engine._terminal_call_forced
    # The state kept what it had before the value it could not hold.
    assert engine._terminal_call_forced is True
