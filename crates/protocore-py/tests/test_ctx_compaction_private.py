# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The private names of compaction against the pin's own.

Each helper is called with the same arguments on the facade's module and on
the pin's module (loaded from the pinned checkout under a private name, so it
runs the pin's code over the facade's types); answers are compared, messages
by their dump, and the coroutines over the same in-memory store and model.
"""
from __future__ import annotations

import dataclasses
import re

import pytest

import protocore.runtime.context.compaction as compaction
from protocore._rs import unbuilt_names
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import (
    COMPACTION_REFERENCE_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY,
    CompactionSourceRef,
    Message,
    MessageRole,
    TextBlock,
    ThinkingBlock,
    ToolResultBlock,
    ToolUseBlock,
)
from protocore.runtime.context.compaction import CompactionState
from protocore.prompts.jinja_provider import JinjaPromptTemplateProvider
from protocore.tests_support.adapters import InMemoryBlobStore, InMemoryLLMProvider

from test_ctx_values import _load

PREFIX = "protocore.runtime.context.compaction."


@pytest.fixture(scope="module")
def pin():
    return _load("runtime/context/compaction.py")


def _dump(message) -> dict:
    return message.model_dump(mode="json", exclude={"created_at"})


def _msg(role: MessageRole, *blocks, **metadata) -> Message:
    return Message(role=role, content_blocks=list(blocks), metadata=metadata)


def _history() -> list[Message]:
    big = "line of output that repeats\n" * 300
    return [
        _msg(MessageRole.user, TextBlock(text="env"), **{COMPACTION_REFERENCE_METADATA_KEY: True}),
        _msg(MessageRole.user, TextBlock(text="prior"), **{SESSION_HISTORY_SEED_METADATA_KEY: True}),
        _msg(MessageRole.user, TextBlock(text="THE TASK: fix the parser")),
        _msg(MessageRole.assistant, ThinkingBlock(text="think"), TextBlock(text="reading"),
             ToolUseBlock(tool_call_id="c1", name="Read", arguments_json='{"path": "src/a.py"}')),
        _msg(MessageRole.tool, ToolResultBlock(tool_call_id="c1", content=big, path="src/a.py")),
        _msg(MessageRole.assistant, TextBlock(text="found it " * 200),
             ToolUseBlock(tool_call_id="c2", name="Grep", arguments_json='{"pattern": "x"}')),
        _msg(MessageRole.tool, ToolResultBlock(tool_call_id="c2", content=big.upper())),
        _msg(MessageRole.user, TextBlock(text="nudge"), **{SYNTHETIC_RECOVERY_METADATA_KEY: "repair"}),
        _msg(MessageRole.user, TextBlock(text="also handle the edge case please")),
        _msg(MessageRole.assistant, TextBlock(text="done " * 300)),
        _msg(MessageRole.assistant, ToolUseBlock(tool_call_id="c3", name="Read", arguments_json="{}")),
        _msg(MessageRole.tool, ToolResultBlock(tool_call_id="c3", content="short")),
    ]


RCS = [
    LoopConstants(),
    LoopConstants(model_context_window=8_000, compaction_keep_recent_turns=1, compaction_mask_min_tokens=10,
                  compaction_mask_keep_recent_results=0, compaction_summary_min_unit_tokens=10,
                  compaction_fold_min_messages=2, compaction_fold_min_tokens=10,
                  compaction_mask_keep_reads_pattern="src/"),
    LoopConstants(model_context_window=4_000, compaction_keep_recent_turns=1, compaction_summary_group_max_tokens=0,
                  compaction_protect_first_user_turn=False, compaction_shed_reasoning_enabled=False),
]


def test_every_name_of_the_module_is_built() -> None:
    left = {n for n in unbuilt_names() if n.startswith(PREFIX)}
    assert not left, sorted(left)


def test_constants_and_classes(pin) -> None:
    for name in ("_INJECTION_REPLACEMENT", "_SPAN_REQUEST_LINE", "_FOLD_REQUEST_LINE"):
        assert getattr(compaction, name) == getattr(pin, name)
    assert [(p.pattern, p.flags) for p in compaction._INJECTION_PATTERNS] == [
        (p.pattern, p.flags) for p in pin._INJECTION_PATTERNS]
    assert all(isinstance(p, re.Pattern) for p in compaction._INJECTION_PATTERNS)
    assert isinstance(compaction._shared_estimator, compaction.TokenEstimator)
    assert compaction._logger.name == PREFIX.rstrip(".")
    outcome = compaction._SummaryOutcome("k", None, 3)
    want = pin._SummaryOutcome("k", None, 3)
    assert [f.name for f in dataclasses.fields(outcome)] == [f.name for f in dataclasses.fields(want)]
    assert (outcome.failure, outcome.recovered, outcome.pointer, outcome.repeatable_failure) == ("", "", "", False)
    with pytest.raises(dataclasses.FrozenInstanceError):
        outcome.failure = "x"  # type: ignore[misc]
    plan = compaction._Tier2Plan(1, 2, [])
    assert plan == compaction._Tier2Plan(1, 2, [])
    assert [f.name for f in dataclasses.fields(plan)] == [f.name for f in dataclasses.fields(pin._Tier2Plan)]

    class Sub(compaction._SummaryOutcome):
        pass

    assert Sub("k", None, 1).anchor_key == "k"
    message = _history()[0]
    cached = compaction._CachedEstimate(message, (1.0,), 5)
    assert cached.message() is message and cached.signature == (1.0,) and cached.tokens == 5
    cached.tokens = 6
    assert cached.tokens == 6

    class SubCached(compaction._CachedEstimate):
        pass

    assert SubCached(message, (), 1).tokens == 1


def test_estimates_answer_as_the_pin(pin) -> None:
    for rc in RCS:
        assert compaction._token_estimate_signature(rc) == pin._token_estimate_signature(rc)
        for message in _history():
            assert compaction._estimate_message_tokens_uncached(message, rc) == \
                pin._estimate_message_tokens_uncached(message, rc)
            assert compaction._reasoning_items_tokens(message, rc) == pin._reasoning_items_tokens(message, rc)
            assert compaction._tier1_sheds_reasoning(message, rc) == pin._tier1_sheds_reasoning(message, rc)
            assert compaction._tier1_reference_candidate(message, rc) == pin._tier1_reference_candidate(message, rc)
            for block in message.content_blocks:
                assert compaction._block_text_for_estimation(block) == pin._block_text_for_estimation(block)
                for threshold in (0, 1, 50, 10_000):
                    assert compaction._tier1_sheds_result(block, rc, threshold) == \
                        pin._tier1_sheds_result(block, rc, threshold)
            assert compaction._tool_use_ids(message) == pin._tool_use_ids(message)
            assert compaction._tool_result_ids(message) == pin._tool_result_ids(message)
            assert compaction._fold_item_text(message) == pin._fold_item_text(message)


def test_text_helpers_answer_as_the_pin(pin) -> None:
    rc = LoopConstants()
    for text in ("", "plain", "PROTOCOL_COMPACTED_TOOL_RESULT_V1:SNAPSHOT|b|ab|3|tool_result||", "x" * 5000,
                 "a\nb\n" * 400):
        assert compaction._content_is_already_compacted(text) == pin._content_is_already_compacted(text)
        for n in (-1, 0, 1, 7, 100):
            assert compaction._content_preview(text, n) == pin._content_preview(text, n)
        for limit in (-5, 0, 1, 64, 200, 100_000):
            assert compaction._clip_middle(text, limit, rc) == pin._clip_middle(text, limit, rc)
    for tokens in (-10, 0, 1, 79, 80, 81, 10_000):
        assert compaction._budget_words(tokens) == pin._budget_words(tokens)
    for key in ("", "abc", "x" * 64):
        assert compaction._compaction_wrapper_floor_tokens(key, rc) == pin._compaction_wrapper_floor_tokens(key, rc)
    ref = CompactionSourceRef(blob_ref="t/blob", sha256="ab", original_tokens=12, label="tool_result",
                              tool_name="Read", preview="")
    for preview in ("", "head … tail"):
        for distinct in ([], ["a", "b"]):
            assert compaction._masked_text(ref, preview, distinct) == pin._masked_text(ref, preview, distinct)
    for pattern in ("src/", "a|b"):
        assert compaction._keep_reads_matcher(pattern).pattern == pin._keep_reads_matcher(pattern).pattern
    with pytest.raises(re.error):
        compaction._keep_reads_matcher("(")


def test_history_helpers_answer_as_the_pin(pin) -> None:
    history = _history()
    for rc in RCS:
        for upto in range(len(history) + 1):
            part = history[:upto]
            assert compaction._compaction_reference_indices(part) == pin._compaction_reference_indices(part)
            assert compaction._operator_turn_indices(part) == pin._operator_turn_indices(part)
            for protect in (None, -1, 0, 3, 100):
                assert compaction._ledger_position(part, protect) == pin._ledger_position(part, protect)
                for keep in (0, 1, 4):
                    assert compaction._effective_eligible_upper(part, keep, protect, rc) == \
                        pin._effective_eligible_upper(part, keep, protect, rc)
                for seeded in (False, True):
                    for keep in (None, 0, 2):
                        kwargs = dict(keep_recent_turns=keep, protect_tail_from_index=protect,
                                      compact_seeded_history=seeded)
                        assert compaction._floor_units(part, rc, **kwargs) == pin._floor_units(part, rc, **kwargs)
            for upper in (-1, 0, 3, upto):
                assert compaction._age_mask_candidates(part, upper, rc) == pin._age_mask_candidates(part, upper, rc)
                for seeded in (False, True):
                    assert compaction._fold_spans(part, upper, rc, compact_seeded_history=seeded) == \
                        pin._fold_spans(part, upper, rc, compact_seeded_history=seeded)
            assert compaction._kept_read_ids(part, rc) == pin._kept_read_ids(part, rc)
            assert compaction._fold_anchor_key(part) == pin._fold_anchor_key(part)
            assert compaction._floor_digest(part, pointer="blob x", rc=rc) == \
                pin._floor_digest(part, pointer="blob x", rc=rc)
            for start, end in ((0, upto), (1, upto), (0, 0)):
                assert compaction._bounded_span(part, start, end, rc) == pin._bounded_span(part, start, end, rc)


def _plan_shape(plan):
    if plan is None:
        return None
    return (plan.synthetic_removed, plan.synthetic_tokens_freed,
            [(u.anchor_idx, tuple(u.indices), key, [id(m) for m in msgs], tokens, seed)
             for u, key, msgs, tokens, seed in plan.jobs])


def test_tier2_planning_answers_as_the_pin(pin) -> None:
    for rc in RCS:
        for kwargs in (dict(keep_recent_turns=None, protect_tail_from_index=None, compact_seeded_history=False,
                            seeds_first_keep_turns=None, retry_failed_units=False),
                       dict(keep_recent_turns=1, protect_tail_from_index=8, compact_seeded_history=True,
                            seeds_first_keep_turns=None, retry_failed_units=True),
                       dict(keep_recent_turns=None, protect_tail_from_index=None, compact_seeded_history=False,
                            seeds_first_keep_turns=1, retry_failed_units=False)):
            ours_history, pin_history = _history(), None
            pin_history = list(ours_history)
            ours = compaction._plan_tier2(ours_history, CompactionState(), rc, **kwargs)
            theirs = pin._plan_tier2(pin_history, pin.CompactionState(), rc, **kwargs)
            assert [id(m) for m in ours_history] == [id(m) for m in pin_history]
            assert _plan_shape(ours) == _plan_shape(theirs)
            if theirs is not None:
                candidates = [(u, k, m, t, s, True) for u, k, m, t, s in theirs.jobs]
                got = compaction._group_small_units(pin_history, candidates, rc)
                want = pin._group_small_units(pin_history, candidates, rc)
                assert [(tuple(u.indices), k, [id(x) for x in m], t, s) for u, k, m, t, s in got] == \
                    [(tuple(u.indices), k, [id(x) for x in m], t, s) for u, k, m, t, s in want]


def test_pruning_answers_as_the_pin(pin) -> None:
    history = _history()
    key = compaction._stable_turn_key(history[3])
    for failed in ({}, {key: 2, "gone": 5}):
        ours = CompactionState(failed_anchor_keys=dict(failed))
        theirs = pin.CompactionState(failed_anchor_keys=dict(failed))
        held = ours.failed_anchor_keys
        compaction._prune_failed_anchor_keys(ours, history)
        pin._prune_failed_anchor_keys(theirs, history)
        assert dict(ours.failed_anchor_keys) == dict(theirs.failed_anchor_keys)
        if not failed:
            assert ours.failed_anchor_keys is held


class _Model(InMemoryLLMProvider):
    async def complete_text(self, request):
        self.queue_response(text="## Progress\nkept the parser fix\n## Facts and values\nsrc/a.py")
        return await super().complete_text(request)


@pytest.mark.asyncio
async def test_store_and_originals_answer_as_the_pin(pin) -> None:
    history = _history()
    for store in (None, InMemoryBlobStore()):
        ours = await compaction._store_originals(history[2:5], store, "t", label="summary x")
        theirs = await pin._store_originals(history[2:5], store, "t", label="summary x")
        assert ours.startswith("blob ") == theirs.startswith("blob ")
        assert (ours == "") == (theirs == "")
        assert await compaction._store_originals([], store, "t", label="x") == ""
    store = InMemoryBlobStore()
    rc = LoopConstants()
    block = history[4].content_blocks[0]
    masked, freed, created = await compaction._mask_result(block, tool_name="Read", blob_store=store,
                                                          tenant_id="t", rc=rc)
    want_masked, want_freed, want_created = await pin._mask_result(block, tool_name="Read", blob_store=store,
                                                                   tenant_id="t", rc=rc)
    assert (freed, created is None) == (want_freed, want_created is None)
    assert created and want_created
    assert masked.content.replace(created, "REF") == want_masked.content.replace(want_created, "REF")
    assert _dump(masked)["metadata"]["compacted"] is True
    masked_message = _msg(MessageRole.tool, masked)
    ours = await compaction._originals_for([masked_message], store, "t")
    theirs = await pin._originals_for([masked_message], store, "t")
    assert ours == theirs == {"c1": block.content}
    assert await compaction._originals_for([masked_message], None, "t") == {}


@pytest.mark.asyncio
async def test_summariser_coroutines_answer_as_the_pin(pin) -> None:
    rc = LoopConstants(model_context_window=32_000)
    history = _history()
    common = dict(compaction_llm=_Model(), rc=rc, model_name="m", observability=None, record_request=None)
    ours = await compaction._run_summariser("system", "material", request_line=compaction._SPAN_REQUEST_LINE,
                                            anchor_key="k", unit_label="u", before_tokens=5_000, budget_tokens=400,
                                            kind="summary", messages_count=3, pointer="", **common)
    theirs = await pin._run_summariser("system", "material", request_line=pin._SPAN_REQUEST_LINE,
                                       anchor_key="k", unit_label="u", before_tokens=5_000, budget_tokens=400,
                                       kind="summary", messages_count=3, pointer="", **common)
    assert (ours.anchor_key, ours.tokens_freed, ours.failure, ours.recovered) == (
        theirs.anchor_key, theirs.tokens_freed, theirs.failure, theirs.recovered)
    assert _dump(ours.replacement) == _dump(theirs.replacement)
    for name, args in (("_summarise_unit", dict(anchor_key="k", unit_label="u", before_tokens=1, tool_names={},
                                                  blob_store=None, tenant_id="t")),
                       ("_fold_span", dict(seed_only=False))):
        with pytest.raises(AttributeError) as raised:
            await getattr(pin, name)(history[3:7], prompts=None, **args, **common)
        with pytest.raises(AttributeError) as ours_raised:
            await getattr(compaction, name)(history[3:7], prompts=None, **args, **common)
        assert str(ours_raised.value) == str(raised.value)
    prompts = JinjaPromptTemplateProvider()
    kwargs = dict(anchor_key="k", unit_label="u", before_tokens=5_000, prompts=prompts, tool_names={},
                  blob_store=None, tenant_id="t", **common)
    ours = await compaction._summarise_unit(history[3:7], **kwargs)
    theirs = await pin._summarise_unit(history[3:7], **kwargs)
    assert (ours.tokens_freed, ours.failure) == (theirs.tokens_freed, theirs.failure)
    assert _dump(ours.replacement) == _dump(theirs.replacement)
    kwargs = dict(prompts=prompts, seed_only=True, **common)
    ours = await compaction._fold_span(history[3:10], **kwargs)
    theirs = await pin._fold_span(history[3:10], **kwargs)
    assert (ours.anchor_key, ours.tokens_freed, ours.failure) == (theirs.anchor_key, theirs.tokens_freed,
                                                                  theirs.failure)
    assert _dump(ours.replacement) == _dump(theirs.replacement)
