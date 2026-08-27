#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Stand in for the upstream tests that read source rather than behaviour.

A handful of upstream tests do not exercise the runtime: they read the
package's own text — walking a constructor's assignments, reading a function's
body for a name, checking that a name has not crept back into a module. Against
a native wheel those tests read the OTHER checkout and pass without proving
anything about what is installed, which is worse than failing.

So each of them is named in ``export/source_shape_exceptions.toml`` and answered
here instead, against the wheel and against this repository's own source. What
the upstream test asserts about text, this asserts about the thing the text was
evidence for.

Exit code is non-zero when anything is wrong, so this can gate a build.
"""
from __future__ import annotations

import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]

problems: list[str] = []


def fail(check: str, message: str) -> None:
    problems.append(f"{check}: {message}")


# ---------------------------------------------------------------------------
# tests/unit/runtime/test_rearm_state_inventory.py
#
# Upstream walks ``QueryEngine.__init__`` and fails when an attribute it
# assigns appears in neither the preserved set nor the reset list. The point is
# that adding a field is a decision about its lifetime, made once, when the
# field is added — and that leaving it out fails loudly rather than stranding an
# agent hundreds of turns later.
# ---------------------------------------------------------------------------


def _fresh_engine():
    from protocore.contracts.runtime_constants import RuntimeConstants
    from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
    from protocore.tests_support.adapters import (
        InMemoryBlobStore,
        InMemoryEventStream,
        InMemoryHookManager,
        InMemoryLLMProvider,
        InMemorySkillStore,
        InMemoryToolRegistry,
    )

    return QueryEngine(
        config=QueryEngineConfig(
            run_id="inventory",
            tenant_id="tenant",
            session_id="session",
            model_name="model",
            rc=RuntimeConstants(model_context_window=4_096),
        ),
        llm_provider=InMemoryLLMProvider(),
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )


def check_rearm_inventory() -> None:
    """Every attribute the engine constructs belongs to exactly one lifetime."""
    from protocore.runtime.query_engine import QueryEngine

    check = "rearm inventory"
    preserved = set(QueryEngine._REARM_PRESERVED_ATTRS)
    reset = set(QueryEngine._REARM_RESET_ATTRS)
    derived = set(QueryEngine._REARM_DERIVED_READERS)
    slots = set(QueryEngine._REARM_SLOT_ATTRS)

    # The state the engine answers to. A native engine has no constructor body
    # to walk, so the inventory is taken from the type itself: every attribute
    # it publishes as state, plus every collection it builds for itself.
    published = {
        name
        for name, value in vars(QueryEngine).items()
        if type(value).__name__ == "getset_descriptor" and not name.startswith("__")
    }
    constructed = (published - derived) | slots

    overlap = preserved & reset
    if overlap:
        fail(check, f"an attribute cannot both survive and reset: {sorted(overlap)}")

    unclassified = constructed - preserved - reset
    if unclassified:
        fail(
            check,
            f"these QueryEngine attributes are in neither list: {sorted(unclassified)}. "
            "Decide whether each one is continuity the next turn needs or a "
            "per-run allowance that must start over. Leaving it out is how a "
            "living agent quietly stops working.",
        )

    stale = (preserved | reset) - constructed
    if stale:
        fail(check, f"classified but no longer constructed: {sorted(stale)}")

    engine = _fresh_engine()
    absent = sorted(name for name in preserved | reset if not hasattr(engine, name))
    if absent:
        fail(check, f"classified but absent on a fresh engine: {absent}")

    shadowed = sorted(derived & (preserved | reset))
    if shadowed:
        fail(check, f"a computed reader cannot also be classified state: {shadowed}")


def check_rearm_resets_and_preserves() -> None:
    """A re-arm rebuilds everything it does not preserve, and preserves the rest."""
    from protocore.runtime.loop_state import LoopState
    from protocore.runtime.query_engine import QueryEngine

    check = "rearm behaviour"
    engine = _fresh_engine()
    fresh = _fresh_engine()
    preserved = sorted(QueryEngine._REARM_PRESERVED_ATTRS)
    reset = sorted(QueryEngine._REARM_RESET_ATTRS)

    before = {name: getattr(engine, name) for name in preserved + reset}

    engine.transition_to(LoopState.RUNNING)
    engine.record_tool_call("gather", ok=True)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()

    if engine.state is not LoopState.PENDING:
        fail(check, f"a re-armed engine is {engine.state!r}, not pending")

    replaced = sorted(
        name for name in preserved if getattr(engine, name) is not before[name]
    )
    if replaced:
        fail(check, f"the re-arm discarded continuity it must carry forward: {replaced}")

    by_value = (str, int, float, bool, type(None), list, dict, set, frozenset, tuple)
    survivors: list[str] = []
    for name in reset:
        after = getattr(engine, name)
        expected = getattr(fresh, name)
        if isinstance(expected, by_value) and isinstance(after, by_value):
            if after != expected:
                survivors.append(f"{name} (is {after!r}, a fresh engine has {expected!r})")
        elif after is before[name]:
            survivors.append(f"{name} (still last turn's object)")
    if survivors:
        fail(check, f"the re-arm left last turn's values behind on: {survivors}")

    for name in QueryEngine._REARM_ATTACHED_DROPPED:
        setattr(engine, name, object())
    engine.transition_to(LoopState.RUNNING)
    engine.transition_to(LoopState.COMPLETED)
    engine.rearm()
    kept = sorted(name for name in QueryEngine._REARM_ATTACHED_DROPPED if hasattr(engine, name))
    if kept:
        fail(check, f"the re-arm kept what is attached after construction: {kept}")


# ---------------------------------------------------------------------------
# tests/unit/runtime/test_query_parallel_subagents.py
#   ::test_delegation_slot_release_is_centralized_in_dispatch_tool
#
# Upstream reads ``_dispatch_tool``'s body for the release and the reacquire,
# and reads the whole module for the name of a per-call-site wrapper that was
# removed. The property is a single choke point: every delegation await goes
# through the one place that releases the tree slot, because re-scattering it
# across call sites is how two recovery loops went uncovered and deadlocked.
# ---------------------------------------------------------------------------

QUERY_BINDING = REPO_ROOT / "crates/protocore-py/src/runtime/query.rs"
QUERY_DECISIONS = REPO_ROOT / "crates/protocore/src/runtime/query.rs"


def check_delegation_choke_point() -> None:
    check = "delegation choke point"
    source = QUERY_BINDING.read_text(encoding="utf-8")
    dispatch = _rust_function(source, "async fn drive_dispatch_tool")
    if dispatch is None:
        fail(check, "the dispatch step is not in query.rs under the name it had")
        return
    for token in (
        "resolve_subagent_tree_permit",
        "release_while_waiting",
        "reacquire",
    ):
        if token not in dispatch:
            fail(check, f"the dispatch step no longer mentions {token!r}")
    if "serial_tree_permit" in source:
        fail(check, "the per-call-site serial wrapper has crept back")


# ---------------------------------------------------------------------------
# tests/unit/runtime/test_history_run_boundary.py
#
# Upstream reads ``query.py`` for the readers of the seeded-turn key. The
# property is that a run tells its own turns from a previous run's by that key,
# in the readers that decide what THIS run has done.
# ---------------------------------------------------------------------------


def check_history_run_boundary() -> None:
    check = "history run boundary"
    source = QUERY_DECISIONS.read_text(encoding="utf-8")
    if "SESSION_HISTORY_SEED_METADATA_KEY" not in source:
        fail(check, "the turn decisions no longer read the seeded-turn key at all")
        return
    from protocore.contracts.types import (
        Message,
        MessageRole,
        TextBlock,
        ToolResultBlock,
    )
    from protocore.contracts.types import SESSION_HISTORY_SEED_METADATA_KEY
    from protocore.runtime.context.compaction import _session_history_seed_indices

    seeded = Message(
        role=MessageRole.user,
        content_blocks=[TextBlock(text="a previous run's turn")],
        metadata={SESSION_HISTORY_SEED_METADATA_KEY: True},
    )
    mine = Message(
        role=MessageRole.user,
        content_blocks=[TextBlock(text="this run's turn")],
    )
    indices = _session_history_seed_indices([seeded, mine])
    if set(indices) != {0}:
        fail(check, f"the seeded turn is not the one selected: {sorted(indices)}")
    assert ToolResultBlock is not None  # the block type the readers walk


def _rust_function(source: str, header: str) -> str | None:
    """The body of one Rust function, by its opening line."""
    start = source.find(header)
    if start < 0:
        return None
    depth = 0
    opened = False
    for index in range(start, len(source)):
        char = source[index]
        if char == "{":
            depth += 1
            opened = True
        elif char == "}":
            depth -= 1
            if opened and depth == 0:
                return source[start : index + 1]
    return None


# ---------------------------------------------------------------------------
# tests/test_core_import_boundary.py
#
# Upstream walks the other package's import graph. The property it is about —
# the pure crate depends on no binding — is a crate test, and this only checks
# that the crate test is still there to fail.
# ---------------------------------------------------------------------------


def check_import_boundary_substitute() -> None:
    check = "import boundary"
    lib = (REPO_ROOT / "crates/protocore/src/lib.rs").read_text(encoding="utf-8")
    if "fn runtime_crate_does_not_depend_on_bindings" not in lib:
        fail(check, "the crate test that stands in for the import-graph lint is gone")


def main() -> int:
    for check in (
        check_rearm_inventory,
        check_rearm_resets_and_preserves,
        check_delegation_choke_point,
        check_history_run_boundary,
        check_import_boundary_substitute,
    ):
        try:
            check()
        except Exception as exc:  # noqa: BLE001 - a check that cannot run is a failure
            fail(check.__name__, f"{type(exc).__name__}: {exc}")
    for line in problems:
        print(f"FAIL  {line}")
    print(f"\n5 checks run, {len(problems)} problems")
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
