# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The extension's history-window modules against the pin's recorded answers.

``export/gate/golden/window.jsonl`` is what the pinned package answered
(``export/gate/golden_cases/window.py``). These tests ask the wheel's facade
modules the same questions. Messages, manifests and dispatch outcomes are
other areas' Python objects; until those are built, the tests hand the
window's functions stand-ins that answer what the functions read
(``model_dump_json``, ``model_copy``, the dataclass fields), which is all the
binding relies on. What the window returns is checked object for object: a
message the reference hands back unchanged must be the very object given.
"""
from __future__ import annotations

import asyncio
import copy
import dataclasses
import json
import logging
import pickle
import weakref
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_roles import ToolArgumentSlot, ToolRole, ToolRoleMap
from protocore.prompts import bundled_prompt_provider
from protocore.runtime import (
    compact_checkpoint,
    history_persist,
    manifest_diff,
    prompt_caching,
    stale_result_trim,
    tool_result_entry_cap,
    tool_result_split,
    untrusted_output,
)

GOLDEN = Path(__file__).resolve().parents[3] / "export" / "gate" / "golden" / "window.jsonl"
CASES = [json.loads(line) for line in GOLDEN.read_text(encoding="utf-8").splitlines()]
AT = "2026-01-01T00:00:00Z"


def cases(fn: str) -> list[Any]:
    return [pytest.param(c, id=c["case"]) for c in CASES if c["fn"] == fn]


def rc(overrides: dict[str, Any]) -> LoopConstants:
    return LoopConstants(**overrides)


ROLES = {
    "conventional": ToolRoleMap.declare(
        {
            "Read": [ToolRole.reads_path],
            "Write": [ToolRole.writes_path],
            "Edit": [ToolRole.edits_path],
            "Grep": [ToolRole.searches_workspace],
            "Bash": [ToolRole.runs_shell],
        },
        argument_aliases={ToolArgumentSlot.path: ["path", "file_path"]},
    ),
}


class Block:
    """A content block as the window reads one: its JSON and ``model_copy``."""

    def __init__(self, spec: dict[str, Any]) -> None:
        self.spec = spec
        self.metadata = spec.get("metadata", {})

    def model_copy(self, *, update: dict[str, Any]) -> Block:
        return Block({**self.spec, **update})


class Msg:
    """A message as the window reads one: ``model_dump_json``, ``content_blocks``, ``model_copy``."""

    def __init__(self, spec: dict[str, Any], blocks: list[Block] | None = None) -> None:
        self.spec = {"created_at": AT, **spec}
        self.content_blocks = blocks if blocks is not None else [Block(b) for b in self.spec["content_blocks"]]
        self.text = "".join(b.spec.get("text", "") for b in self.content_blocks if b.spec.get("kind") == "text")

    def model_dump_json(self) -> str:
        return json.dumps({**self.spec, "content_blocks": [b.spec for b in self.content_blocks]})

    def model_copy(self, *, update: dict[str, Any]) -> Msg:
        return Msg(self.spec, list(update["content_blocks"]))


# --------------------------------------------------------------------------
# prompt_caching, tool_result_split


def test_max_breakpoints_and_an_empty_history() -> None:
    assert prompt_caching.MAX_BREAKPOINTS == 4
    assert prompt_caching.apply_system_and_3([]) == []
    assert prompt_caching.apply_system_and_3(()) == []


@pytest.mark.parametrize("case", cases("project_result_content"))
def test_split_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    p = tool_result_split.project_result_content(given["content"], rc=rc(given["rc"]),
                                                 canonical_ref=given["canonical_ref"])
    assert [p.content, p.dropped_chars, p.is_shortened] == case["output"]


def test_an_untouched_text_is_the_same_object_and_projection_is_a_frozen_dataclass() -> None:
    text = "x" * 10
    p = tool_result_split.project_result_content(text, rc=LoopConstants())
    assert p.content is text
    cls = tool_result_split.ResultProjection
    assert dataclasses.is_dataclass(cls)
    assert [f.name for f in dataclasses.fields(cls)] == ["content", "dropped_chars"]
    assert cls("a") == cls("a", 0) and hash(cls("a")) == hash(cls("a", 0))
    assert repr(cls("a", 2)) == "ResultProjection(content='a', dropped_chars=2)"
    with pytest.raises(dataclasses.FrozenInstanceError):
        p.content = "y"  # type: ignore[misc]
    assert dataclasses.replace(p, dropped_chars=3) == cls(text, 3)
    assert pickle.loads(pickle.dumps(cls("a", 1))) == cls("a", 1)
    assert cls.__match_args__ == ("content", "dropped_chars")


# --------------------------------------------------------------------------
# stale_result_trim


@pytest.mark.parametrize("case", cases("trim_stale_results"))
def test_trim_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    history = [Msg(m) for m in given["history"]]
    view, sticky = stale_result_trim.trim_stale_results(
        history, rc(given["rc"]), bundled_prompt_provider(),
        pinned_ids=given["pinned"], already_trimmed=given["trimmed"],
        **({"roles": ROLES[given["roles"]]} if given["roles"] else {}))
    assert sorted(sticky) == case["output"]["sticky"]
    assert isinstance(sticky, frozenset) and isinstance(view, list)
    for before, after, want in zip(history, view, case["output"]["view"], strict=True):
        if want is None:
            assert after is before
            continue
        assert after is not before
        for got_block, want_block in zip(after.content_blocks, want["content_blocks"], strict=True):
            if want_block["kind"] == "tool_result":
                assert got_block.spec["content"] == want_block["content"]
                assert got_block.spec["metadata"] == want_block["metadata"]


@pytest.mark.parametrize("case", cases("stale_trim_batch_chars"))
def test_batch_chars_as_the_pin(case: dict[str, Any]) -> None:
    assert stale_result_trim.stale_trim_batch_chars(rc(case["input"]["rc"])) == case["output"]


def test_trim_helpers() -> None:
    assert stale_result_trim._protected_prefixes(" Cite:, ,Source: ") == ("Cite:", "Source:")
    assert stale_result_trim._carried_lines("head\nSource: a\nbody\n", 3, ("Source:",)) == ["Source: a"]
    text = stale_result_trim._shortened("x" * 50, 10, (), bundled_prompt_provider(), 6)
    assert text.startswith("x" * 10 + "\n[trimmed: 10 chars kept, 40 removed")
    assert stale_result_trim._widest_rest("x" * 50, (), bundled_prompt_provider(), 6) > 0

    class Boom:
        def render(self, name: str, context: dict[str, Any]) -> str:
            raise LookupError(name)

    with pytest.raises(LookupError, match="result_stale_trim"):
        stale_result_trim._shortened("x" * 50, 10, (), Boom(), 6)


# --------------------------------------------------------------------------
# compact_checkpoint


@pytest.mark.parametrize("case", cases("tracked_tool_names"))
def test_tracked_names_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    roles = ROLES[given["roles"]] if given["roles"] else None
    args = (rc(given["rc"]),) if roles is None else (rc(given["rc"]), roles)
    assert list(compact_checkpoint.tracked_tool_names(*args)) == case["output"]


@pytest.mark.parametrize("case", cases("checkpoint_from_dict"))
def test_checkpoint_rows_as_the_pin(case: dict[str, Any]) -> None:
    raw = case["input"]["raw"]
    assert compact_checkpoint.CompactCheckpoint.from_dict(raw).to_dict() == case["output"]


@pytest.mark.parametrize("case", cases("overflow_should_compact"))
def test_overflow_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    assert compact_checkpoint.overflow_should_compact(
        used_tokens=given["used"], window=given["window"], rc=rc(given["rc"])) == case["output"]


@pytest.mark.parametrize("case", [c for c in cases("build_checkpoint") if "keep" in c.values[0]["input"]])
def test_build_checkpoint_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    history = [Msg(m) for m in given["history"]]
    ckpt = compact_checkpoint.build_checkpoint(
        history, keep_recent_turns=given["keep"], instructions=given["instructions"], reason="auto",
        enabled=given.get("enabled", True), tracked_tool_names=("Write", "Read"))
    want = case["output"]["checkpoint"]
    assert (None if ckpt is None else ckpt.to_dict()) == want


def test_checkpoint_is_a_mutable_dataclass() -> None:
    cls = compact_checkpoint.CompactCheckpoint
    c = cls("e", "s", 2)
    assert c.file_op_facts == [] and c.instructions == "" and c.reason == "manual"
    c.summary = "t"
    assert c.summary == "t"
    assert [f.name for f in dataclasses.fields(cls)] == [
        "entry_id", "summary", "retained_from_index", "file_op_facts", "instructions", "reason"]
    assert not cls.__dataclass_params__.frozen
    assert dataclasses.replace(c, entry_id="f") == cls("f", "t", 2)
    with pytest.raises(TypeError):
        hash(c)
    assert cls("a", "b", 1).file_op_facts is not cls("a", "b", 1).file_op_facts


# --------------------------------------------------------------------------
# untrusted_output


@pytest.mark.parametrize("case", cases("fence_untrusted_output"))
def test_fence_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    assert [untrusted_output.fence_id(given["text"]),
            untrusted_output.fence_untrusted_output(given["text"], tool_name=given["tool_name"])] == case["output"]


def test_fence_with_a_host_renderer() -> None:
    seen: list[Any] = []

    def render(name: str, /, **context: Any) -> str:
        seen.append((name, context))
        return "<{fence_id}>{content}".format(**context)

    assert untrusted_output.fence_untrusted_output("t", tool_name="w", render=render) == \
        f"<{untrusted_output.fence_id('t')}>t"
    assert seen == [("untrusted_tool_output", {"tool_name": "w", "fence_id": untrusted_output.fence_id("t"),
                                               "content": "t"})]
    assert untrusted_output.fence_overhead_text(tool_name="w", render=render) == f"<{untrusted_output.fence_id('')}>"
    assert untrusted_output.UNTRUSTED_TOOL_OUTPUT_TEMPLATE == "untrusted_tool_output"
    assert untrusted_output._FENCE_ID_HEX == 12


@dataclasses.dataclass(frozen=True)
class Outcome:
    """The fields of the pin's ``DispatchOutcome`` the window reads and replaces."""

    tool_call: Any
    success: bool
    content: str
    is_error: bool
    approval_required: bool = False
    ask_user_required: bool = False
    external_call_required: bool = False
    metadata: dict[str, Any] | None = None
    canonical_content: str | None = None
    canonical_ref: str | None = None


def outcome(fields: dict[str, Any]) -> Outcome:
    return Outcome(tool_call=SimpleNamespace(id="call_1", name="web_fetch"), success=True, is_error=False,
                   **fields)


def outcome_dump(o: Outcome) -> dict[str, Any]:
    return {"content": o.content, "canonical_content": o.canonical_content, "canonical_ref": o.canonical_ref,
            "metadata": o.metadata}


@pytest.mark.parametrize("case", cases("fence_untrusted_result"))
def test_fence_result_as_the_pin(case: dict[str, Any]) -> None:
    o = outcome(case["input"]["outcome"])
    after = untrusted_output.fence_untrusted_result(o)
    if case["output"] is None:
        assert after is o
    else:
        assert outcome_dump(after) == case["output"]


# --------------------------------------------------------------------------
# tool_result_entry_cap


class Blobs:
    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []

    async def put(self, *, tenant_id: str, content: bytes, content_type: str, metadata: dict) -> Any:
        import hashlib

        await asyncio.sleep(0)
        self.calls.append({"tenant_id": tenant_id, "size": len(content), "content_type": content_type,
                           "metadata": metadata})
        return SimpleNamespace(ref="blob://" + hashlib.sha256(content).hexdigest()[:16])


@pytest.mark.parametrize("case", cases("cap_fresh_result"))
def test_entry_cap_as_the_pin(case: dict[str, Any], caplog: pytest.LogCaptureFixture) -> None:
    given = case["input"]
    blobs = Blobs()
    o = outcome(given["outcome"])
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.tool_result_entry_cap"):
        after = asyncio.run(tool_result_entry_cap.cap_fresh_result(
            o, rc=rc(given["rc"]), blob_store=blobs, tenant_id="t1", reserve_tokens=given["reserve"]))
    want = case["output"]
    assert (None if after is o else outcome_dump(after)) == want["result"]
    assert blobs.calls == want["puts"]
    if want["result"] is not None:
        assert any(r.getMessage().startswith("DIAG tool_result.cut_on_entry") for r in caplog.records)


def test_entry_cap_helpers() -> None:
    assert tool_result_entry_cap.TOOL_RESULT_CUT_ON_ENTRY_METADATA_KEY == "protocore.tool_result_cut_on_entry"
    assert "only the first 5 characters" in tool_result_entry_cap._pointer(
        original_tokens=9, limit=3, kept_chars=5, ref="r")
    assert "5 characters are omitted" in tool_result_entry_cap._middle_marker(
        original_tokens=9, limit=3, omitted_chars=5, ref="r")
    head = tool_result_entry_cap._head_within("word " * 100, 10, LoopConstants())
    tail = tool_result_entry_cap._tail_within("word " * 100, 10, LoopConstants())
    assert 0 < len(head) < 500 and 0 < len(tail) < 500
    assert tool_result_entry_cap._head_within("abc", 0, LoopConstants()) == ""
    assert tool_result_entry_cap.logger.name == "protocore.runtime.tool_result_entry_cap"


# --------------------------------------------------------------------------
# manifest_diff


def manifest(spec: dict[str, Any]) -> Any:
    def value(v: dict[str, Any]) -> Any:
        return SimpleNamespace(**v)

    return SimpleNamespace(model_dump_json=lambda: json.dumps(spec), messages=value(spec["messages"]),
                           extra=value(spec["extra"]))


@pytest.mark.parametrize("case", cases("diff_request_manifests"))
def test_manifest_diff_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    kwargs: dict[str, Any] = {}
    for side in ("previous", "current"):
        body = (given["bodies"] or {}).get(side)
        if body is not None:
            kwargs[f"{side}_messages"] = body["bytes"].encode() if isinstance(body, dict) else body
    d = manifest_diff.diff_request_manifests(manifest(given["previous"]), manifest(given["current"]), **kwargs)
    assert {"changed": list(d.changed), "prefix_break": d.prefix_break,
            "first_changed_message": d.first_changed_message, "history_known": d.history_known,
            "describe": d.describe()} == case["output"]


def test_manifest_diff_shape_and_helpers() -> None:
    cls = manifest_diff.ManifestDiff
    d = cls(("model",), "model", None, True)
    assert dataclasses.is_dataclass(d) and cls.__dataclass_params__.frozen
    with pytest.raises(dataclasses.FrozenInstanceError):
        d.changed = ()  # type: ignore[misc]
    assert d == cls(("model",), "model", None, True) and hash(d) == hash(cls(("model",), "model", None, True))
    assert manifest_diff._PREFIX_ORDER == ("model", "tools", "system_prompt", "messages")
    assert manifest_diff._PART_WORDS["tools"] == "the tool catalogue"
    assert manifest_diff._first_difference([1, 2], [1, 2, 3]) is None
    assert manifest_diff._first_difference([1, 2], [1]) == 1
    assert manifest_diff._decode('{"a": 1}') is None and manifest_diff._decode(b"[1]") == [1]
    extra = SimpleNamespace(extra=SimpleNamespace(inline='{"volatile_suffix_messages": true}'))
    assert manifest_diff._volatile_suffix(extra) is True


# --------------------------------------------------------------------------
# history_persist


class Item:
    """A message as the persister sees one: an object with an identity."""

    def __init__(self, text: str) -> None:
        self.text = text


class Engine:
    def __init__(self) -> None:
        self.history: list[Item] = []
        self._persisted: tuple[Any, ...] | None = None
        self.persisted_history_epoch = 0
        self.session_state_changed = False

    @property
    def persisted_history_marker(self) -> Any:
        return self._persisted

    def note_history_persisted(self, history: Any) -> None:
        self._persisted = tuple(weakref.ref(m) for m in history)

    def note_session_state_persisted(self) -> None:
        self.session_state_changed = False

    def forget_persisted_history(self) -> None:
        self._persisted = None
        self.persisted_history_epoch += 1


def names(seq: Any) -> list[str]:
    return [m.text for m in seq]


def edit(engine: Engine, op: list[Any]) -> bool:
    kind = op[0]
    if kind == "append":
        engine.history.append(Item(op[1]))
    elif kind == "replace":
        engine.history[op[1]] = Item(op[2])
    elif kind == "truncate":
        del engine.history[op[1]:]
    elif kind == "rebuild":
        engine.history = [Item(m.text) for m in engine.history]
    elif kind == "state":
        engine.session_state_changed = True
    elif kind == "forget":
        engine.forget_persisted_history()
    else:
        return False
    return True


@pytest.mark.parametrize("case", cases("persist_history"))
def test_persist_history_as_the_pin(case: dict[str, Any]) -> None:
    given = case["input"]
    engine = Engine()
    told: list[Any] = []
    disown = [False]

    def incremental(eng: Engine, delta: Any) -> None:
        assert isinstance(delta, history_persist.HistoryDelta)
        told.append({"history": names(delta.history), "appended": names(delta.appended),
                     "persisted_through": delta.persisted_through, "rewritten": delta.rewritten,
                     "session_state_changed": delta.session_state_changed})
        if disown[0]:
            eng.forget_persisted_history()

    def full(eng: Engine) -> None:
        told.append({"full": names(eng.history)})
        if disown[0]:
            eng.forget_persisted_history()

    if given["store"] in ("delta", "both"):
        engine.persist_history_delta = incremental  # type: ignore[attr-defined]
    if given["store"] in ("full", "both"):
        engine.persist_session_history = full  # type: ignore[attr-defined]
    observed = []
    for op in given["ops"]:
        if edit(engine, op):
            continue
        if op[0] == "disown":
            disown[0] = op[1]
        elif op[0] == "persist":
            told.clear()
            history_persist.persist_history(engine)
            observed.append({"told": list(told),
                             "marker": None if engine.persisted_history_marker is None
                             else len(engine.persisted_history_marker),
                             "state": engine.session_state_changed})
    assert observed == case["output"]


@pytest.mark.parametrize("case", cases("history_rewrite"))
def test_history_rewrite_as_the_pin(case: dict[str, Any]) -> None:
    before = [Item(t) for t in case["input"]["before"]]
    after = [before[x] if isinstance(x, int) else Item(x) for x in case["input"]["after"]]
    assert history_persist.history_rewrite(before, after) == case["output"]


async def ordered(ops: list[list[Any]]) -> list[Any]:
    engine = Engine()
    calls: list[Any] = []
    failures = [0]

    async def write(delta: Any) -> None:
        calls.append({"rewritten": delta.rewritten, "history": names(delta.history),
                      "appended": names(delta.appended), "state": delta.session_state_changed})
        await asyncio.sleep(0)
        if failures[0]:
            failures[0] -= 1
            raise RuntimeError("the store is down")

    persister = history_persist.OrderedHistoryPersister(write)
    persister.attach(engine)
    observed = []
    for op in ops:
        if edit(engine, op):
            continue
        if op[0] == "fail":
            failures[0] = op[1]
        elif op[0] == "persist":
            history_persist.persist_history(engine)
        elif op[0] == "full":
            persister.persist_session_history(engine)
        elif op[0] == "flush":
            try:
                await persister.flush()
                error = None
            except history_persist.HistoryPersistError as exc:
                error = str(exc)
                assert isinstance(exc.__cause__, RuntimeError)
            observed.append({"calls": list(calls), "error": error, "behind": persister.behind,
                             "pending": persister.pending,
                             "marker": None if engine.persisted_history_marker is None
                             else len(engine.persisted_history_marker)})
            calls.clear()
    return observed


@pytest.mark.parametrize("case", cases("ordered_persister"))
def test_ordered_persister_as_the_pin(case: dict[str, Any], caplog: pytest.LogCaptureFixture) -> None:
    with caplog.at_level(logging.WARNING, logger="protocore.runtime.history_persist"):
        assert asyncio.run(ordered(case["input"]["ops"])) == case["output"]
    for record in caplog.records:
        assert record.getMessage() == "session history write failed; the next write rewrites it whole"
        assert record.exc_info is not None and record.exc_info[0] is RuntimeError


def test_ordered_persister_tasks_order_and_cancel() -> None:
    async def scenario() -> None:
        engine = Engine()
        gate = asyncio.Event()
        landed: list[list[str]] = []

        async def write(delta: Any) -> None:
            if not landed:
                await gate.wait()
            landed.append(names(delta.history))

        persister = history_persist.OrderedHistoryPersister(write, name="custom")
        assert isinstance(persister, history_persist.HistoryPersister)
        persister.attach(engine)
        engine.history.append(Item("one"))
        history_persist.persist_history(engine)
        engine.history.append(Item("two"))
        history_persist.persist_history(engine)
        assert persister.pending == 2 and persister._tail.get_name() == "custom"
        await asyncio.sleep(0)
        gate.set()
        await persister.flush()
        assert landed == [["one"], ["one", "two"]]
        # A cancelled write leaves the store behind.
        gate.clear()
        landed.clear()
        engine.history.append(Item("three"))
        history_persist.persist_history(engine)
        await asyncio.sleep(0)
        persister.cancel()
        with pytest.raises(history_persist.HistoryPersistError):
            await persister.flush()
        assert persister.behind and engine.persisted_history_marker is None

    asyncio.run(scenario())


def test_a_hand_over_outside_a_running_loop_is_refused() -> None:
    engine = Engine()
    persister = history_persist.OrderedHistoryPersister(lambda delta: None)
    persister.attach(engine)
    engine.history.append(Item("one"))
    with pytest.raises(RuntimeError):
        history_persist.persist_history(engine)


def test_the_plain_persister_falls_back_to_the_full_write() -> None:
    written: list[Any] = []

    class Store(history_persist.HistoryPersister):
        def persist_session_history(self, engine: Any) -> None:
            written.append(engine)

    Store().persist_history_delta("e", None)
    assert written == ["e"]
    with pytest.raises(NotImplementedError):
        history_persist.HistoryPersister().persist_session_history("e")
    whole = history_persist._whole((Item("a"),), True)
    assert whole.rewritten and whole.persisted_through == 0 and whole.appended == () and whole.session_state_changed
    assert copy.copy(whole) == whole
