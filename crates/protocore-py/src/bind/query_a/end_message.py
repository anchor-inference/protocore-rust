# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``_end_message_with_results(engine, flags, policies, end)``: the end every
assistant message that made tool calls goes through.

What must be Python of it is that it is an async generator over the seams it
walks (``inspect.isasyncgenfunction`` holds, ``aclose`` reaches the policy it
is in). Every step is the module's own name, read off
``protocore.runtime.query`` when it is reached; the turn itself runs the
crate's function of the same name.
"""


def build(native):
    async def _end_message_with_results(engine, flags, policies, end):
        """The end every assistant message that made tool calls goes through."""
        from protocore.contracts.turn_policy import TurnCoordinate, TurnDirective
        from protocore.runtime import query as _query

        stop = _query._policy_message_stop(engine, "tool_use")
        if end.stream_cut:
            # The usage of a message the run stopped reading may be its own
            # estimate; the numbers stay numbers and this says so.
            stop.payload["stream_cut"] = True
        yield stop

        if engine.config.rc.compaction_per_iteration_enabled:
            await _query._calibrate_near_compaction_trigger(engine)
        _turn = _query._turn_at(engine, flags, TurnCoordinate.iteration_end)
        async for _policy_evt in policies.apply(_turn):
            yield _policy_evt
        end.max_messages = _query._turn_budget_after(_turn.outcome, end.max_messages, flags)
        if _turn.outcome.directive is TurnDirective.end_turn:
            end.leave = True
            return
        if _turn.outcome.directive is TurnDirective.restart_turn:
            if _turn.outcome.rebuild_context:
                end.current_context = await _query._rebuild_context_for_recovery(engine)
            return

        _turn = _query._turn_at(engine, flags, TurnCoordinate.turn_end, dispatched_tools=True)
        async for _policy_evt in policies.apply(_turn):
            yield _policy_evt
        end.max_messages = _query._turn_budget_after(_turn.outcome, end.max_messages, flags)
        if _turn.outcome.directive is TurnDirective.end_turn:
            end.leave = True
            return
        if _turn.outcome.directive is TurnDirective.restart_turn:
            if _turn.outcome.rebuild_context:
                end.current_context = await _query._rebuild_context_for_recovery(engine)
            return

        await _query._reload_live_control(engine)
        async for _bg_evt in _query._background_wake_events(engine):
            yield _bg_evt
        steer_evt = _query._inject_steer_into_history(engine)
        if steer_evt is not None:
            yield steer_evt
            _query._release_message_calls(engine)
            await _query._persist_live_control(engine)
        tool_defs = _query.build_tool_surface(engine)
        next_history, _ = _query._llm_history(engine)
        end.current_context = engine.context_manager.build_context(
            history=next_history,
            tools=tool_defs,
            system_prompt_sections=engine.config.system_prompt_sections,
            skill_index_block=await _query._run_catalogue_blocks(engine),
            skills_loaded=engine._skill_loaded_bundles,
        )

    _end_message_with_results.__module__ = "protocore.runtime.query"
    return _end_message_with_results
