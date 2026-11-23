# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions ``test_ctx_remask.py`` asks of the seeded-turn re-mask.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. A history starts
with a seed's newest full turn, each message tagged with the masked form the
next seed would carry (``SESSION_SEED_MASKED_FORM_METADATA_KEY``), and is
handed to ``is_seeded_full``, ``_masked_form``, ``remask_surplus_tokens``,
``remask_seeded_turns`` (at several targets), ``tier1_has_work``,
``run_tier1_truncation`` and a manager's ``run_compaction`` /
``has_proactive_work``; every answer is the result and the history after it,
as JSON. Collected by pytest it asks nothing.
"""
from __future__ import annotations

import asyncio
import json
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def _cases() -> dict[str, Any]:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import (
        SESSION_HISTORY_SEED_METADATA_KEY,
        SESSION_SEED_MASKED_FORM_METADATA_KEY,
        Message,
        MessageRole,
        TextBlock,
        ThinkingBlock,
        ToolResultBlock,
        ToolUseBlock,
    )
    from protocore.runtime.context import compaction as cp
    from protocore.runtime.context.compaction import CompactionState
    from protocore.runtime.context.manager import ContextManager
    from protocore.tests_support.adapters import InMemoryBlobStore

    def text(role: MessageRole, body: str) -> Message:
        return Message(role=role, content_blocks=[TextBlock(text=body)])

    def call(cid: str, reasoning: str | None = None) -> Message:
        return Message(
            role=MessageRole.assistant,
            content_blocks=[ToolUseBlock(tool_call_id=cid, name="Search", arguments_json="{}")],
            reasoning_content=reasoning,
        )

    def result(cid: str, body: str) -> Message:
        return Message(role=MessageRole.tool, content_blocks=[ToolResultBlock(tool_call_id=cid, content=body)])

    def tag(full: Message, masked: Message | None, *, seeded: bool = True) -> Message:
        form = (
            {"drop": True, "message": None}
            if masked is None
            else {"drop": False, "message": masked.model_dump(mode="json", exclude={"metadata", "created_at"})}
        )
        metadata = {**full.metadata, SESSION_SEED_MASKED_FORM_METADATA_KEY: form}
        if seeded:
            metadata[SESSION_HISTORY_SEED_METADATA_KEY] = True
        return full.model_copy(update={"metadata": metadata})

    def seed() -> list[Message]:
        thinking = Message(role=MessageRole.assistant, content_blocks=[ThinkingBlock(text="thinking " * 300)])
        return [
            tag(text(MessageRole.user, "question 1"), text(MessageRole.user, "question 1")),
            tag(thinking, None),
            tag(call("s1"), call("s1")),
            tag(
                result("s1", "result line of the previous turn\n" * 1_500),
                result("s1", "[masked]"),
            ),
            tag(text(MessageRole.assistant, "answer 1 " * 50), text(MessageRole.assistant, "answer 1")),
        ]

    def run() -> list[Message]:
        return [
            *seed(),
            text(MessageRole.user, "the new task"),
            call("n1", reasoning="current loop reasoning " * 40),
            result("n1", "bulky current output\n" * 600),
            text(MessageRole.user, "a message queued during the batch"),
        ]

    def dump(history: list[Message]) -> list[Any]:
        return [m.model_dump(mode="json", exclude={"created_at"}) for m in history]

    def remask(result: Any) -> dict[str, int]:
        return {
            "tokens_freed": result.tokens_freed,
            "messages_removed": result.messages_removed,
            "tagged_left": result.tagged_left,
            "messages_modified": result.messages_modified,
        }

    def error(exc: BaseException) -> dict[str, Any]:
        return {
            "raised": [c.__name__ for c in type(exc).__mro__ if c.__name__ in {"ValidationError", "ValueError"}],
            "text": str(exc),
        }

    rc = LoopConstants(model_context_window=16_384)
    out: dict[str, Any] = {}

    history = run()
    out["is_seeded_full"] = [cp.is_seeded_full(m) for m in history]
    odd = text(MessageRole.user, "odd").model_copy(update={"metadata": {SESSION_SEED_MASKED_FORM_METADATA_KEY: "form"}})
    out["is_seeded_full_not_a_dict"] = cp.is_seeded_full(odd)
    out["masked_form"] = [
        None if (masked := cp._masked_form(m)) is None else masked.model_dump(mode="json", exclude={"created_at"})
        for m in [*history, odd]
    ]
    out["masked_form_keeps_created_at"] = cp._masked_form(history[0]).created_at == history[0].created_at
    out["surplus"] = cp.remask_surplus_tokens(history, rc)
    for target in (None, 0, 1, 500, 5_000, 10**9):
        work = run()
        out[f"remask[{target}]"] = {
            "result": remask(cp.remask_seeded_turns(work, rc, free_target_tokens=target)),
            "history": dump(work),
        }
    work = run()
    kept = work[3]
    cp.remask_seeded_turns(work, rc, free_target_tokens=1)
    out["remask_keeps_untouched_objects"] = work[2] is kept and work[0] is not run()[0]

    out["tier1_has_work"] = [
        cp.tier1_has_work(run(), rc, 10**9, keep_recent_turns=1),
        cp.tier1_has_work(run()[5:], rc, 10**9, keep_recent_turns=1),
    ]

    for name, kwargs in {
        "plain": {"keep_recent_turns": 1},
        "protected": {"keep_recent_turns": 1, "protect_tail_from_index": 6, "mask_by_age": True},
        "target": {"keep_recent_turns": 1, "mask_by_age": True, "free_target_tokens": 300},
    }.items():
        work = run()
        tier1 = asyncio.run(cp.run_tier1_truncation(work, InMemoryBlobStore(), "t", rc, 500, **kwargs))
        out[f"tier1[{name}]"] = {
            "tokens_freed": tier1.tokens_freed,
            "messages_modified": tier1.messages_modified,
            "masked_by_age": tier1.masked_by_age,
            "refs": len(tier1.blob_refs_created),
            "history": [
                {"role": m["role"], "reasoning": m["reasoning_content"] is not None, "blocks": len(m["content_blocks"])}
                for m in dump(work)
            ],
        }

    for overhead in (2_000, 8_000):
        work = run()
        manager = ContextManager(rc=rc, blob_store=InMemoryBlobStore(), compaction_llm=None)
        out[f"proactive[{overhead}]"] = manager.has_proactive_work(
            work, CompactionState(), force=False, protect_tail_from_index=6, llm_tiers=False
        )
        attempt = asyncio.run(
            manager.run_compaction(
                history=work, compaction_state=CompactionState(), tenant_id="t", model_name="m",
                overhead_tokens=overhead, llm_tiers=False, protect_tail_from_index=6,
            )
        )
        out[f"pass[{overhead}]"] = {
            "fixed": attempt.fixed_tokens,
            "target": attempt.target_tokens,
            "before": attempt.prompt_before,
            "after": attempt.prompt_after,
            "outcome": attempt.outcome,
            "tier1": [attempt.tier1.tokens_freed, attempt.tier1.messages_modified, attempt.tier1.masked_by_age],
            "seeded_left": sum(cp.is_seeded_full(m) for m in work),
            "history": [
                {"role": m["role"], "reasoning": m["reasoning_content"] is not None, "blocks": len(m["content_blocks"])}
                for m in dump(work)
            ],
        }

    bad = text(MessageRole.user, "bad " * 50).model_copy(
        update={"metadata": {SESSION_SEED_MASKED_FORM_METADATA_KEY: {"drop": False, "message": {"role": "nobody"}}}}
    )
    for name, call_it in {
        "masked_form": lambda h: cp._masked_form(h[1]),
        "surplus": lambda h: cp.remask_surplus_tokens(h, rc),
        "remask": lambda h: cp.remask_seeded_turns(h, rc),
        "tier1": lambda h: asyncio.run(cp.run_tier1_truncation(h, InMemoryBlobStore(), "t", rc, 500)),
    }.items():
        work = [seed()[0], bad, text(MessageRole.user, "task")]
        try:
            call_it(work)
            answer: Any = "returned"
        except Exception as exc:  # noqa: BLE001 - the class and the text are the answer
            answer = error(exc)
        out[f"invalid[{name}]"] = {"answer": answer, "first_masked": not cp.is_seeded_full(work[0])}

    # A seeded full turn the re-mask replaces first, then a removable message
    # whose form does not validate, then rounds that put the history over the
    # trigger: the pass raises after it replaced the first one.
    def over_trigger() -> list[Message]:
        seeded = tag(text(MessageRole.assistant, "previous answer " * 400), text(MessageRole.assistant, "previous answer"))
        refused = text(MessageRole.assistant, "bad " * 50).model_copy(update={"metadata": dict(bad.metadata)})
        history = [seeded, text(MessageRole.user, "first question"), refused]
        for i in range(6):
            history += [text(MessageRole.user, f"q{i} " * 1_100), text(MessageRole.assistant, f"a{i} " * 1_100)]
        return history

    work = [*over_trigger(), text(MessageRole.user, "task")]
    try:
        asyncio.run(
            ContextManager(rc=rc, blob_store=InMemoryBlobStore(), compaction_llm=None).run_compaction(
                history=work, compaction_state=CompactionState(), tenant_id="t", model_name="m",
                overhead_tokens=2_000, llm_tiers=False,
            )
        )
        answer = "returned"
    except Exception as exc:  # noqa: BLE001 - the class and the text are the answer
        answer = error(exc)
    out["invalid[pass]"] = {"answer": answer, "first_masked": not cp.is_seeded_full(work[0]), "history": dump(work)}

    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    engine = QueryEngine(
        config=QueryEngineConfig(run_id="r", tenant_id="t", account_id="a", session_id="s", model_name="m", rc=rc),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    engine.history.extend(over_trigger())

    async def drive() -> None:
        async for _ in engine.run(text(MessageRole.user, "task")):
            pass

    try:
        asyncio.run(drive())
        answer = "returned"
    except Exception as exc:  # noqa: BLE001 - the class and the text are the answer
        answer = error(exc)
    out["invalid[engine]"] = {
        "answer": answer,
        "first_masked": not cp.is_seeded_full(engine.history[0]),
        "messages": len(engine.history),
    }
    return out


if __name__ == "__main__":
    print(json.dumps(_cases(), sort_keys=True))
