# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The index helpers of compaction answer as the reference's do.

``_is_compaction_summary``, ``_first_user_turn_index``,
``_session_history_seed_indices`` and ``_foldable_indices`` are the crate's
own functions the tiers use; the binding hands them a history and gives back
what the reference's return (an ``int`` or ``None``, a ``frozenset``).
"""
from __future__ import annotations

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.types import (
    COMPACTION_REFERENCE_METADATA_KEY,
    COMPACTION_SUMMARY_METADATA_KEY,
    SESSION_HISTORY_SEED_METADATA_KEY,
    SYNTHETIC_RECOVERY_METADATA_KEY,
    SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
    Message,
    MessageRole,
    TextBlock,
)
from protocore.runtime.context.compaction import (
    _first_user_turn_index,
    _foldable_indices,
    _is_compaction_summary,
    _session_history_seed_indices,
)


def _msg(role: MessageRole, text: str, **metadata: object) -> Message:
    return Message(role=role, content_blocks=[TextBlock(text=text)], metadata=metadata)


def test_a_summary_is_known_by_its_flag_its_legacy_role_or_its_wrapper() -> None:
    assert _is_compaction_summary(
        _msg(MessageRole.user, "x", **{COMPACTION_SUMMARY_METADATA_KEY: True})
    )
    assert _is_compaction_summary(_msg(MessageRole.system, "legacy summary"))
    assert _is_compaction_summary(_msg(MessageRole.user, "  <compacted-turn id=1>…"))
    assert not _is_compaction_summary(_msg(MessageRole.user, "plain"))
    # The flag must be the boolean ``True``, as ``is True`` reads it.
    assert not _is_compaction_summary(
        _msg(MessageRole.user, "x", **{COMPACTION_SUMMARY_METADATA_KEY: 1})
    )


def test_the_first_user_turn_skips_seeds_references_and_summaries() -> None:
    history = [
        _msg(MessageRole.user, "prior", **{SESSION_HISTORY_SEED_METADATA_KEY: True}),
        _msg(MessageRole.user, "env", **{COMPACTION_REFERENCE_METADATA_KEY: True}),
        _msg(MessageRole.user, "s", **{COMPACTION_SUMMARY_METADATA_KEY: True}),
        _msg(MessageRole.assistant, "a"),
        _msg(MessageRole.user, "THE TASK"),
    ]
    assert _first_user_turn_index(history) == 4
    assert _first_user_turn_index(history[:4]) is None
    assert _first_user_turn_index([]) is None


def test_seed_indices_are_a_frozenset_of_the_seeded_positions() -> None:
    history = [
        _msg(MessageRole.user, "p", **{SESSION_HISTORY_SEED_METADATA_KEY: True}),
        _msg(MessageRole.assistant, "q", **{SESSION_HISTORY_SEED_METADATA_KEY: True}),
        _msg(MessageRole.user, "new"),
    ]
    found = _session_history_seed_indices(history)
    assert isinstance(found, frozenset)
    assert found == frozenset({0, 1})
    assert _session_history_seed_indices(history[2:]) == frozenset()


def test_foldable_indices_protect_the_task_seeds_and_recovery_turns() -> None:
    rc = LoopConstants(compaction_fold_keep_operator_turns=1)
    history = [
        _msg(MessageRole.user, "task"),
        _msg(MessageRole.user, "old summary", **{COMPACTION_SUMMARY_METADATA_KEY: True}),
        _msg(
            MessageRole.user,
            "repair",
            **{SYNTHETIC_RECOVERY_METADATA_KEY: SYNTHETIC_RECOVERY_TERMINAL_REPAIR},
        ),
        _msg(MessageRole.user, "seeded", **{SESSION_HISTORY_SEED_METADATA_KEY: True}),
        _msg(MessageRole.user, "older operator turn"),
        _msg(MessageRole.user, "latest operator turn"),
    ]
    found = _foldable_indices(history, len(history), rc)
    assert isinstance(found, frozenset)
    assert found == frozenset({1, 4})
    # Reactive recovery lifts the seed protection for a plain seeded turn.
    assert _foldable_indices(history, len(history), rc, compact_seeded_history=True) == frozenset(
        {1, 3, 4}
    )
    # The bound is ``range(min(eligible_upper, len(history)))``.
    assert _foldable_indices(history, 2, rc) == frozenset({1})
    assert _foldable_indices(history, -3, rc) == frozenset()
    assert _foldable_indices(history, 10_000, rc) == frozenset({1, 4})


def test_units_skip_summaries_and_keep_a_tool_pair_together() -> None:
    from protocore.contracts.types import ToolResultBlock, ToolUseBlock
    from protocore.runtime.context.compaction import (
        _build_summarisation_units,
        _SummarisationUnit,
    )

    history = [
        _msg(MessageRole.user, "task"),
        _msg(MessageRole.system, "<compacted-turn id='legacy'>prior</compacted-turn>"),
        Message(
            role=MessageRole.assistant,
            content_blocks=[ToolUseBlock(tool_call_id="c1", name="Read", arguments_json="{}")],
        ),
        Message(
            role=MessageRole.tool,
            content_blocks=[ToolResultBlock(tool_call_id="c1", content="r")],
        ),
        _msg(MessageRole.assistant, "aged"),
        _msg(MessageRole.user, "recent"),
    ]
    units = _build_summarisation_units(history, eligible_upper=5, protected_indices=frozenset({0}))
    assert all(isinstance(u, _SummarisationUnit) for u in units)
    assert [(u.anchor_idx, u.indices) for u in units] == [(2, (2, 3)), (4, (4,))]
    assert units[0] == _SummarisationUnit(anchor_idx=2, indices=(2, 3))
    assert repr(units[1]) == "_SummarisationUnit(anchor_idx=4, indices=(4,))"
    # The pair straddling the bound is skipped whole; the task is a unit
    # unless protected.
    assert [u.anchor_idx for u in _build_summarisation_units(history, 3)] == [0]
