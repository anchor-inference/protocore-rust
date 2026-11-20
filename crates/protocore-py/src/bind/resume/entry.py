# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``resume(engine, snapshot, ...)``: the one public resume entry.

What must be Python of it is that it is an async generator over the drives it
chooses between (``inspect.isasyncgenfunction`` holds, ``aclose`` reaches the
drive it is in). Every step is native: the restore
(``engine.resume_from_snapshot``), the closing of a parked call
(``_abandon_parked_call``, ``_settle_parked_call``), the drives
(``resume_interrupts``, ``resume_approved_tool``, ``engine.run``), each read
off ``protocore.runtime.query`` when it is reached.
"""


def build(native):
    abandon = native._abandon_parked_call
    settle = native._settle_parked_call
    message_text = native._message_text

    async def resume(
        engine,
        snapshot,
        *,
        approved_tool_call=None,
        message=None,
        abandon_approval=False,
        resolutions=None,
        allow_partial_resolution=False,
    ):
        """Pick a stored run back up and drive it — the one public resume entry."""
        from protocore.contracts.interrupt import InterruptKind
        from protocore.runtime import query as _query
        from protocore.runtime.loop_state import LoopState

        if approved_tool_call is not None and message is not None:
            raise ValueError(
                "resume() takes an approved tool call or a message, not both: "
                "an approved call resumes the tool that was waiting, a message "
                "opens a new turn."
            )
        if approved_tool_call is not None and abandon_approval:
            raise ValueError(
                "resume() cannot both execute an approved tool call and abandon "
                "the approval it was waiting for."
            )
        if resolutions is not None and (
            approved_tool_call is not None or message is not None or abandon_approval
        ):
            raise ValueError(
                "resume() takes a resolution map or one of the single-answer "
                "arguments, not both: the map already says, per interrupt, which "
                "of approve, deny, answer and abandon happened."
            )
        if allow_partial_resolution and resolutions is None:
            raise ValueError(
                "allow_partial_resolution says which interrupts a resolution map "
                "may leave parked, and there is no map to say it about."
            )

        await engine.resume_from_snapshot(snapshot)

        if resolutions is not None:
            async for event in _query.resume_interrupts(
                engine, resolutions, allow_partial=allow_partial_resolution
            ):
                yield event
            return

        if approved_tool_call is not None:
            async for event in _query.resume_approved_tool(engine, approved_tool_call):
                yield event
            return

        if engine.state is LoopState.AWAITING:
            parked = engine.pending_interrupts
            # Only a question is answered by the next message: an external
            # call's result comes from its executor.
            answerable = tuple(
                item for item in parked if item.kind is InterruptKind.question
            )
            if abandon_approval:
                for item in parked:
                    abandon(engine, item)
                    engine.release_interrupt(item.interrupt_id)
            elif message is not None and len(parked) == len(answerable) == 1:
                waiting = parked[0]
                settle(
                    engine,
                    tool_call_id=waiting.tool_call_id,
                    content=message_text(message),
                    is_error=False,
                    operator_reply=waiting.kind is InterruptKind.question,
                )
                engine.release_interrupt(waiting.interrupt_id)
            elif parked:
                raise ValueError(
                    "this run is waiting on "
                    f"{[(item.interrupt_id, item.kind.value, item.tool_call_id) for item in parked]}"
                    "; resuming without answering would leave those calls with no "
                    "result, and the wire repair would then report calls nobody "
                    "decided on, and questions the model really asked, to the "
                    "model as failures. Pass resolutions to answer them all, "
                    "approved_tool_call for the single-approval case, or "
                    "abandon_approval=True to close them as never answered; a "
                    "parked external call is handed over again with "
                    "redispatch_external_calls once its executor is back."
                )
            engine.transition_to(LoopState.RUNNING)

        async for event in engine.run(message):
            yield event

    resume.__module__ = "protocore.runtime.query"
    resume.__qualname__ = "resume"
    return resume
