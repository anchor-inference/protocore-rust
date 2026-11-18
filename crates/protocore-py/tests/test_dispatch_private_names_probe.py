# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The questions asked of the pin and the wheel about the private names of
``runtime.tool_dispatch``, ``runtime.query_engine`` and ``contracts.types``.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer.
``test_dispatch_private_names.py`` runs it twice and compares. Collected by
pytest it asks nothing.

An answer is ``["ok", shape]`` or ``["raised", exception type, message]``;
:func:`shape` writes a value as plain JSON (a pattern as its text and flags,
an enum member as its class and value, a dataclass or a model as its class
and fields) so two implementations that agree give the same JSON.
"""
from __future__ import annotations

import asyncio
import dataclasses
import enum
import json
import logging
import math
import pickle
import re
import sys
import types
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def shape(value: Any, depth: int = 0) -> Any:
    if depth > 40:
        return "<deep>"
    if value is None or isinstance(value, (bool, str)):
        return value
    if isinstance(value, int):
        return value if abs(value) < 2**53 else ["bigint", str(value)]
    if isinstance(value, float):
        return ["float", repr(value)]
    if isinstance(value, enum.Enum):
        return ["enum", type(value).__name__, value.value]
    if isinstance(value, re.Pattern):
        return ["pattern", value.pattern, int(value.flags)]
    if isinstance(value, type):
        return ["type", value.__name__]
    if isinstance(value, logging.Logger):
        return ["logger", value.name, value.level]
    if isinstance(value, dict):
        return ["dict", [[shape(k, depth + 1), shape(v, depth + 1)] for k, v in value.items()]]
    if isinstance(value, (frozenset, set)):
        return [type(value).__name__, sorted((shape(v, depth + 1) for v in value), key=repr)]
    if isinstance(value, tuple):
        return ["tuple", [shape(v, depth + 1) for v in value]]
    if isinstance(value, list):
        return ["list", [shape(v, depth + 1) for v in value]]
    if dataclasses.is_dataclass(value):
        return ["dataclass", type(value).__name__,
                [[f.name, shape(getattr(value, f.name), depth + 1)] for f in dataclasses.fields(value)]]
    if hasattr(value, "model_dump"):
        dumped = value.model_dump(mode="json")
        for key in ("id", "server_ts_ms", "created_at", "timestamp"):
            dumped.pop(key, None)
        return ["model", type(value).__name__, shape(dumped, depth + 1)]
    return ["object", type(value).__name__]


def ask(fn) -> Any:
    try:
        return ["ok", shape(fn())]
    except BaseException as exc:  # noqa: BLE001 - the answer is the exception
        return ["raised", type(exc).__name__, str(exc)]


def run(coro_fn) -> Any:
    return ask(lambda: asyncio.run(coro_fn()))


def main() -> None:
    from protocore.contracts import types as ct
    from protocore.contracts.run_state import RunScopedState
    from protocore.contracts.tool_registry import ToolVisibilityPolicy
    from protocore.contracts.tools import Tool, ToolContext
    from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult
    from protocore.runtime import query_engine as qe
    from protocore.runtime import tool_dispatch as td
    from protocore.runtime.events import EventType, TurnEvent

    answers: dict[str, Any] = {}

    def case(name: str, fn) -> None:
        answers[name] = ask(fn)

    ns = types.SimpleNamespace

    # --- tool_dispatch: values ------------------------------------------------------------
    texts = [
        "error 12 at /tmp/a.py line 4: 'quoted' \"double\" `tick` see https://x.example/a?b=1 ",
        "id 123e4567-e89b-12d3-a456-426614174000 token deadbeefdeadbeef00 timed out after 30s",
        "bash: foo: COMMAND NOT FOUND; [{'type': 'missing', 'loc': ('content',)}] {'type' : 'string_type'}",
        "finalization_contract", "Final_contract", "", "ünïcode 42 /путь/файл",
    ]
    for name in ("_UUID_RE", "_HEX_TOKEN_RE", "_NUMBER_RE", "_TIMEOUT_DURATION_RE",
                 "_SHELL_CMD_MISSING_PATTERNS", "_STRING_TYPE_VALIDATION_PATTERN", "_QUOTED_REGEX",
                 "_FILE_PATH_REGEX", "_ERROR_URL_PATTERN", "_CONTRACT_HALLUCINATION"):
        case(f"td.{name}", lambda name=name: getattr(td, name))
        case(f"td.{name}.use", lambda name=name: [
            [getattr(td, name).findall(t), getattr(td, name).sub("<x>", t)] for t in texts])
    case("td._ARGUMENT_ERRORS", lambda: td._ARGUMENT_ERRORS)
    case("td._logger", lambda: [td._logger, td._logger is logging.getLogger("protocore.runtime.tool_dispatch")])

    case("td._admission_deferred.none", lambda: td._admission_deferred(ns(evidence=None)))
    case("td._admission_deferred.true", lambda: td._admission_deferred(ns(evidence=ns(admission_deferred=True))))
    case("td._admission_deferred.value", lambda: td._admission_deferred(ns(evidence=ns(admission_deferred="x"))))
    case("td._admission_deferred.missing", lambda: td._admission_deferred(ns()))

    for label, args, kw in [
        ("none", (None, "k"), {"default": True}), ("empty", ({}, "k"), {"default": "d"}),
        ("true", ({"k": True}, "k"), {"default": False}), ("int", ({"k": 1}, "k"), {"default": False}),
        ("false", ({"k": False}, "k"), {"default": True}), ("other_key", ({"j": True}, "k"), {"default": None}),
        ("no_default", ({"k": True}, "k"), {}),
    ]:
        case(f"td._metadata_flag.{label}", lambda a=args, k=kw: td._metadata_flag(*a, **k))

    rc_ctx = lambda rc: ns(run_state=ns(rc=rc, cancel_event="ev"))  # noqa: E731
    case("td._run_constants.none", lambda: td._run_constants(ns(run_state=None)))
    case("td._run_constants.rc", lambda: td._run_constants(rc_ctx(ns(a=1))))
    for label, value in [("5", 5), ("0", 0), ("neg", -1), ("bool", True), ("big", 2**70), ("str", "7"),
                         ("float", 3.0), ("none", None)]:
        case(f"td._resolve_max_data_nesting_depth.{label}",
             lambda v=value: td._resolve_max_data_nesting_depth(rc_ctx(ns(max_data_nesting_depth=v))))
        case(f"td._tool_cancel_drain_seconds.{label}",
             lambda v=value: td._tool_cancel_drain_seconds(rc_ctx(ns(tool_cancel_drain_seconds=v))))
    for label, value in [("nan", math.nan), ("inf", math.inf), ("half", 0.5)]:
        case(f"td._tool_cancel_drain_seconds.{label}",
             lambda v=value: td._tool_cancel_drain_seconds(rc_ctx(ns(tool_cancel_drain_seconds=v))))
    case("td._resolve_max_data_nesting_depth.no_rc", lambda: td._resolve_max_data_nesting_depth(ns(run_state=None)))
    case("td._resolve_max_data_nesting_depth.missing", lambda: td._resolve_max_data_nesting_depth(rc_ctx(ns())))
    case("td._tool_cancel_drain_seconds.no_state", lambda: td._tool_cancel_drain_seconds(ns(run_state=None)))
    case("td._run_cancel_event.none", lambda: td._run_cancel_event(ns(run_state=None)))
    case("td._run_cancel_event.event", lambda: td._run_cancel_event(rc_ctx(None)))

    for label, value in [("5", 5), ("neg", -1), ("true", True), ("str", "12"), ("spaced", " 7 "),
                         ("underscore", "1_000"), ("bad", "x"), ("float", 3.9), ("none", None),
                         ("big", 2**80), ("nan", math.nan), ("inf", math.inf), ("list", [1])]:
        case(f"td._coerce_non_negative_int.{label}", lambda v=value: td._coerce_non_negative_int(v))

    for label, tool, flat in [
        ("defer", ns(should_defer=True, default_timeout_ms=1500), 90),
        ("defer_str", ns(should_defer=True, default_timeout_ms="2000"), 90),
        ("defer_zero", ns(should_defer=True, default_timeout_ms=0), 90),
        ("defer_neg", ns(should_defer=True, default_timeout_ms=-5), 90),
        ("defer_none", ns(should_defer=True), 90),
        ("truthy_not_true", ns(should_defer=1, default_timeout_ms=1500), 90),
        ("plain", ns(), 30),
        ("flat_str", ns(), "30"),
        ("flat_bad", ns(), "x"),
        ("big", ns(should_defer=True, default_timeout_ms=10**20), 1),
    ]:
        case(f"td._resolve_tool_timeout_seconds.{label}",
             lambda t=tool, f=flat: td._resolve_tool_timeout_seconds(t, flat_timeout_seconds=f))
    case("td._resolve_tool_timeout_seconds.positional", lambda: td._resolve_tool_timeout_seconds(ns(), 3))

    for label, content, warning in [
        ("plain", "out", {"message": "  careful  "}), ("empty_content", "", {"message": "m"}),
        ("no_message", "x", {}), ("none_message", "x", {"message": None}), ("int_message", "x", {"message": 5}),
        ("blank", "x", {"message": "   "}), ("none_content", None, {"message": "m"}),
        ("zero_content", 0, {"message": "m"}), ("int_content", 7, {"message": "m"}),
    ]:
        case(f"td._append_soft_cap_warning_to_content.{label}",
             lambda c=content, w=warning: td._append_soft_cap_warning_to_content(c, w))
    blank_content = object()
    case("td._append_soft_cap_warning_to_content.identity",
         lambda: td._append_soft_cap_warning_to_content(blank_content, {}) is blank_content)

    warn = {"tool_name": "Read", "limit": 2, "count": 2, "status": "reached", "message": "m"}
    soft, softs = td.TOOL_CALL_SOFT_CAP_METADATA_KEY, td.TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY
    for label, metadata in [("none", None), ("empty", {}), ("other", {"a": 1}),
                            ("list", {softs: [{"old": 1}]}), ("not_list", {softs: "no"})]:
        case(f"td._merge_soft_cap_warning_metadata.{label}",
             lambda m=metadata: td._merge_soft_cap_warning_metadata(m, warn))

    def merged_identity():
        bag = {"x": object()}
        merged = td._merge_soft_cap_warning_metadata(bag, warn)
        return [merged is bag, merged["x"] is bag["x"], merged[soft] is merged[softs][-1], merged[soft] is warn]
    case("td._merge_soft_cap_warning_metadata.identity", merged_identity)

    def event(kind, payload):
        return TurnEvent(type=kind, run_id="run-1", payload=payload)
    for label, kind, payload in [
        ("blocks", EventType.TOOL_RESULT, {"content_blocks": [{"type": "image"}, {"type": "text", "text": "a"},
                                                               {"type": "text", "text": "b"}]}),
        ("no_blocks", EventType.TOOL_RESULT, {"x": 1}),
        ("empty_blocks", EventType.TOOL_RESULT, {"content_blocks": []}),
        ("error", EventType.TOOL_RESULT, {"error": {"kind": "execution"}, "content_blocks": "no"}),
        ("other_type", EventType.MESSAGE_START, {"x": 1}),
    ]:
        case(f"td._annotate_tool_result_event.{label}", lambda k=kind, p=payload: td._annotate_tool_result_event(
            event(k, p), warning=warn, content="annotated", metadata={"m": 1}))
    other = event(EventType.MESSAGE_START, {})
    case("td._annotate_tool_result_event.identity", lambda: td._annotate_tool_result_event(
        other, warning=warn, content="c", metadata={}) is other)

    for label, args, kw in [
        ("final_legacy", ("finalization_contract",), {}),
        ("final_typed", ("finalization_contract",), {"finalize_terminal": True}),
        ("final_truthy", ("finalization_contract",), {"finalize_terminal": 1}),
        ("other_typed", ("subagent_contract",), {"finalize_terminal": True}),
        ("int_name", (5,), {"finalize_terminal": True}),
        ("positional_flag", ("x_contract", True), {}),
    ]:
        case(f"td._contract_hallucination_hint.{label}",
             lambda a=args, k=kw: td._contract_hallucination_hint(*a, **k))

    kind = td.DispatchErrorKind.validation
    for label, args in [("plain", (kind, "m")), ("extra", (kind, "m", {"a": 1})), ("none", (kind, "m", None)),
                        ("empty", (kind, "m", {})), ("object_message", (kind, 5, {"a": [1]})),
                        ("not_kind", ("x", "m"))]:
        case(f"td._dispatch_replay_metadata.{label}", lambda a=args: td._dispatch_replay_metadata(*a))

    deep = []
    cursor = deep
    for _ in range(6):
        cursor.append([])
        cursor = cursor[0]
    for label, value, limit in [
        ("scalar", 5, 0), ("flat", {"a": 1}, 1), ("flat_zero", {"a": 1}, 0), ("deep", deep, 6),
        ("deep_over", deep, 7), ("deep_under", deep, 5), ("float_limit", deep, 6.5), ("bool", [[1]], True),
        ("neg", [], -1), ("tuple", (1, (2, (3,))), 2), ("none_scalar", "x", None), ("none_container", [], None),
        ("big", deep, 2**70),
    ]:
        case(f"td._nesting_exceeds.{label}", lambda v=value, m=limit: td._nesting_exceeds(v, m))

    for label, value in [("none", None), ("empty", []), ("names", ["b", "a", "b"]), ("text", "ab"),
                         ("not_iterable", 5)]:
        case(f"td._declared_allowlist.{label}", lambda v=value: td._declared_allowlist(v))
    given = frozenset({"a"})
    case("td._declared_allowlist.identity", lambda: td._declared_allowlist(given) is given)

    definition = ToolDefinition(name="Grep", description="Search files. More text.",
                                parameters=ToolParameterSchema(properties={"q": {"type": "string"}}))
    grep = ns(name="Grep", definition=definition)
    adv_key = td.ADVERTISED_TOOLS_METADATA_KEY if hasattr(td, "ADVERTISED_TOOLS_METADATA_KEY") else (
        "protocore.advertised_tools")
    for label, metadata, policy, allow in [
        ("unseen", {adv_key: frozenset({"Read"})}, ToolVisibilityPolicy(), None),
        ("seen", {adv_key: ["Grep"]}, ToolVisibilityPolicy(), None),
        ("no_list", {}, ToolVisibilityPolicy(), None),
        ("not_a_list", {adv_key: "Read"}, ToolVisibilityPolicy(), None),
        ("blocked", {adv_key: ("Read",)}, ToolVisibilityPolicy(blocked=frozenset({"Grep"})), None),
        ("allow_out", {adv_key: {"Read"}}, ToolVisibilityPolicy(), frozenset({"Read"})),
        ("allow_in", {adv_key: {"Read"}}, ToolVisibilityPolicy(), frozenset({"Grep"})),
    ]:
        ctx = ToolContext(run_id="r", tenant_id="t", session_id="s", metadata=metadata)
        case(f"td._unseen_tool_signature.{label}",
             lambda c=ctx, p=policy, a=allow: td._unseen_tool_signature(c, grep, p, a))

    # --- tool_dispatch: the soft cap and the cancel race ----------------------------------
    def soft_cap_run():
        state = RunScopedState(tool_call_soft_caps={"Read": 2, "Zero": 0})
        ctx = ToolContext(run_id="r", tenant_id="t", session_id="s", run_state=state)

        async def go():
            out = []
            for name in ("Read", "Read", "Read", "Zero", "Other"):
                out.append(await td._record_tool_call_soft_cap_warning(ctx=ctx, tool_name=name))
            cap = state.tool_call_soft_cap_state
            return [out, dict(cap.counts), list(cap.warnings)]
        return asyncio.run(go())
    case("td._record_tool_call_soft_cap_warning.counts", soft_cap_run)
    case("td._record_tool_call_soft_cap_warning.no_state", lambda: asyncio.run(
        td._record_tool_call_soft_cap_warning(ctx=ToolContext(run_id="r", tenant_id="t", session_id="s"),
                                              tool_name="Read")))
    case("td._record_tool_call_soft_cap_warning.positional",
         lambda: td._record_tool_call_soft_cap_warning(None, "Read"))

    class SleepTool(Tool):
        def __init__(self, sleep: float, fail: BaseException | None = None) -> None:
            self.sleep, self.fail, self.calls = sleep, fail, 0

        @property
        def name(self) -> str:
            return "Sleep"

        @property
        def definition(self) -> ToolDefinition:
            return ToolDefinition(name="Sleep", description="Sleeps.", parameters=ToolParameterSchema())

        async def invoke(self, context, arguments):
            self.calls += 1
            await asyncio.sleep(self.sleep)
            if self.fail is not None:
                raise self.fail
            return ToolResult(tool_call_id="", content=f"slept {arguments.get('n')}")

    def raced(sleep, timeout, *, preset=False, fire_after=None, fail=None):
        async def go():
            tool = SleepTool(sleep, fail)
            event = asyncio.Event()
            if preset:
                event.set()
            ctx = ToolContext(run_id="run-9", tenant_id="t", session_id="s",
                              run_state=RunScopedState(cancel_event=event, rc=ns(tool_cancel_drain_seconds=0.05)))
            if fire_after is not None:
                asyncio.get_running_loop().call_later(fire_after, event.set)
            try:
                result = await td._invoke_tool_raced_with_cancel(
                    tool=tool, ctx=ctx, final_args={"n": 3}, effective_timeout=timeout, cancel_event=event)
                return ["result", result.content, result.is_error, tool.calls]
            except BaseException as exc:  # noqa: BLE001
                return ["raised", type(exc).__name__, str(exc), isinstance(exc, asyncio.CancelledError), tool.calls]
        return asyncio.run(go())
    case("td._invoke_tool_raced_with_cancel.done", lambda: raced(0.0, 5.0))
    case("td._invoke_tool_raced_with_cancel.preset", lambda: raced(0.0, 5.0, preset=True))
    case("td._invoke_tool_raced_with_cancel.in_flight", lambda: raced(5.0, 10.0, fire_after=0.05))
    case("td._invoke_tool_raced_with_cancel.timeout", lambda: raced(5.0, 0.05))
    case("td._invoke_tool_raced_with_cancel.raises", lambda: raced(0.0, 5.0, fail=KeyError("boom")))

    # --- query_engine ---------------------------------------------------------------------
    case("qe._logger", lambda: [qe._logger, qe._logger is logging.getLogger("protocore.runtime.query_engine")])
    case("qe._READER_TURN_INTERIOR_EVENT_TYPES", lambda: qe._READER_TURN_INTERIOR_EVENT_TYPES)
    case("qe._REQUIRED_CONTINUITY_FIELDS", lambda: qe._REQUIRED_CONTINUITY_FIELDS)
    for label, value in [("5", 5), ("neg", -3), ("bool", True), ("str", "4"), ("float", 2.0), ("none", None),
                         ("big", 2**70)]:
        case(f"qe._as_snapshot_count.{label}", lambda v=value: qe._as_snapshot_count(v))

    PA = qe.PromptAnchor
    case("qe.PromptAnchor.make", lambda: [PA("m", 10, ()), repr(PA("m", 10, ())), PA.__match_args__])
    case("qe.PromptAnchor.kw", lambda: PA(model="m", prompt_tokens=1, prefix=(1,)))
    case("qe.PromptAnchor.eq", lambda: [PA("m", 1, ()) == PA("m", 1, ()), PA("m", 1, ()) == PA("m", 2, ()),
                                        hash(PA("m", 1, ())) == hash(PA("m", 1, ()))])
    case("qe.PromptAnchor.missing", lambda: PA("m"))
    case("qe.PromptAnchor.extra", lambda: PA("m", 1, (), 4))
    case("qe.PromptAnchor.setattr_field", lambda: setattr(PA("m", 1, ()), "model", "x"))
    case("qe.PromptAnchor.setattr_other", lambda: type(ask(lambda: setattr(PA("m", 1, ()), "other", 1))[1]))
    case("qe.PromptAnchor.fields", lambda: [f.name for f in dataclasses.fields(PA)])
    case("qe.PromptAnchor.pickle", lambda: pickle.loads(pickle.dumps(PA("m", 3, ()))) == PA("m", 3, ()))
    case("qe.PromptAnchor.replace", lambda: dataclasses.replace(PA("m", 3, ()), model="n"))
    case("qe.PromptAnchor.is_dataclass", lambda: dataclasses.is_dataclass(PA))

    class SubAnchor(PA):
        def doubled(self):
            return self.prompt_tokens * 2
    case("qe.PromptAnchor.subclass", lambda: [SubAnchor("m", 4, ()).doubled(), isinstance(SubAnchor("m", 4, ()), PA),
                                              SubAnchor("m", 4, ()) == PA("m", 4, ())])

    class InitAnchor(PA):
        def __init__(self, model, *, extra):
            super().__init__(model, 1, ())
            object.__setattr__(self, "extra", extra) if hasattr(self, "__dict__") else None
    case("qe.PromptAnchor.subclass_init", lambda: [InitAnchor("m", extra=2).model, InitAnchor("m", extra=2).prompt_tokens])

    RC = qe._RunContinuity
    full = dict(compact_checkpoint=None, active_rule_paths=["a"], discovered_rules=[], session_grants=[],
                profile_audit=[], spans=[], discovered_tools=["T"], deferred_tool_groups=None,
                tool_group_rules_given=("g",), tool_group_rules_mark="", skill_catalog_block_sha256=None)
    case("qe._RunContinuity.make", lambda: [RC(**full), repr(RC(**full))])
    case("qe._RunContinuity.eq", lambda: RC(**full) == RC(**full))
    case("qe._RunContinuity.hash", lambda: hash(RC(**full)))
    case("qe._RunContinuity.setattr", lambda: setattr(RC(**full), "spans", []))
    case("qe._RunContinuity.missing", lambda: RC(compact_checkpoint=None))

    class SubContinuity(RC):
        pass
    case("qe._RunContinuity.subclass", lambda: [SubContinuity(**full).active_rule_paths,
                                                 setattr(SubContinuity(**full), "note", 1)])

    for label, raw in [
        ("valid", {"model": "m", "prompt_tokens": 5, "prefix_length": 0}),
        ("zero_tokens", {"model": "m", "prompt_tokens": 0, "prefix_length": 0}),
        ("bool_tokens", {"model": "m", "prompt_tokens": True, "prefix_length": 0}),
        ("neg_prefix", {"model": "m", "prompt_tokens": 5, "prefix_length": -1}),
        ("float", {"model": "m", "prompt_tokens": 5.0, "prefix_length": 0}),
        ("no_model", {"prompt_tokens": 5, "prefix_length": 0}),
        ("model_int", {"model": 1, "prompt_tokens": 5, "prefix_length": 0}),
        ("big", {"model": "m", "prompt_tokens": 2**70, "prefix_length": 2**70}),
        ("list", ["m", 5, 0]), ("none", None),
    ]:
        case(f"qe._parse_prompt_anchor.{label}", lambda r=raw: qe._parse_prompt_anchor(r))

    from protocore.contracts import observability as obs
    schema_key = obs.REQUEST_MANIFEST_SCHEMA_KEY
    version = getattr(obs, "REQUEST_MANIFEST_SCHEMA_VERSION", 1)
    for label, snap in [
        ("absent", {}), ("none", {"last_request_manifest": None}),
        ("list", {"last_request_manifest": [1]}), ("str", {"last_request_manifest": "x"}),
        ("valid", {"last_request_manifest": {schema_key: version, "manifest_id": "m-1", "x": [1]}}),
        ("no_version", {"last_request_manifest": {"manifest_id": "m-1"}}),
        ("bad_version", {"last_request_manifest": {schema_key: 999, "manifest_id": "m-1"}}),
        ("no_id", {"last_request_manifest": {schema_key: version}}),
        ("empty_id", {"last_request_manifest": {schema_key: version, "manifest_id": ""}}),
        ("int_id", {"last_request_manifest": {schema_key: version, "manifest_id": 5}}),
    ]:
        case(f"qe._parse_request_manifest_reference.{label}",
             lambda s=snap: qe._parse_request_manifest_reference(s))
    ref = {schema_key: version, "manifest_id": "m-1"}
    case("qe._parse_request_manifest_reference.copy",
         lambda: qe._parse_request_manifest_reference({"last_request_manifest": ref}) is ref)

    for label, snap in [
        ("absent", {}), ("none", {"last_step_settings": None}), ("list", {"last_step_settings": []}),
        ("valid", {"last_step_settings": {"turn_id": "t", "model": "m"}}),
        ("invalid", {"last_step_settings": {"turn_id": "t"}}),
    ]:
        case(f"qe._parse_step_settings.{label}", lambda s=snap: qe._parse_step_settings(s))

    def cause_of_invalid():
        try:
            qe._parse_step_settings({"last_step_settings": {"turn_id": 1}})
        except ValueError as exc:
            return [type(exc.__cause__).__name__, exc.__cause__ is not None]
    case("qe._parse_step_settings.cause", cause_of_invalid)

    snapshot = {
        "compact_checkpoint": {"entry_id": "e1", "summary": 5, "retained_from_index": -2,
                               "file_op_facts": ["a", 1], "reason": "auto"},
        "active_rule_paths": ["x.md", 3, "y.md"],
        "discovered_rules": [{"path": "p", "body": "b"}, "junk", {"origin": "user"}],
        "session_grants": [{"kind": "program", "value": "git"}],
        "profile_audit": [{"a": 1}, 2],
        "spans": [{"name": "s", "attributes": {"k": "v"}}, {"attributes": None}, 3],
        "discovered_tools": ["Read", {"name": "Grep"}, 5],
        "deferred_tool_groups": ["g1", 2],
        "tool_group_rules_given": ["r", None],
        "tool_group_rules_mark": "mark",
        "skill_catalog_block_sha256": "abc",
    }
    case("qe._parse_run_continuity.full", lambda: qe._parse_run_continuity(snapshot))
    case("qe._parse_run_continuity.empty_values", lambda: qe._parse_run_continuity(
        {**{k: None for k in snapshot}, "discovered_rules": []}))
    case("qe._parse_run_continuity.strings", lambda: qe._parse_run_continuity(
        {**snapshot, "active_rule_paths": "ab", "tool_group_rules_given": "cd", "deferred_tool_groups": "x",
         "tool_group_rules_mark": 5, "skill_catalog_block_sha256": 7}))
    case("qe._parse_run_continuity.missing", lambda: qe._parse_run_continuity(
        {k: v for k, v in snapshot.items() if k != "spans"}))
    case("qe._parse_run_continuity.bad_checkpoint", lambda: qe._parse_run_continuity(
        {**snapshot, "compact_checkpoint": [1]}))
    case("qe._parse_run_continuity.rules_not_list", lambda: qe._parse_run_continuity(
        {**snapshot, "discovered_rules": ()}))
    case("qe._parse_run_continuity.not_iterable", lambda: qe._parse_run_continuity(
        {**snapshot, "spans": 5}))

    def grant_identity():
        from protocore.runtime.permission_widen import CommandGrant
        grant = CommandGrant.from_dict({"kind": "program", "value": "ls"})
        got = qe._parse_run_continuity({**snapshot, "session_grants": [grant, "row"]})
        return [got.session_grants[0] is grant, got.session_grants[1]]
    case("qe._parse_run_continuity.grant_identity", grant_identity)

    # --- contracts.types ------------------------------------------------------------------
    case("ct._ORIGIN_BY_RECOVERY_KIND", lambda: ct._ORIGIN_BY_RECOVERY_KIND)
    case("ct._ORIGIN_VALUES", lambda: ct._ORIGIN_VALUES)
    bag = {"a": [1, {"b": 2.5}]}
    case("ct._reject_non_finite_floats.ok", lambda: ct._reject_non_finite_floats(bag, field="F") is bag)
    nested = {"a": 1}
    for _ in range(205):
        nested = {"n": nested}
    for label, value in [
        ("nan", {"a": [1, {"b": math.nan}]}), ("inf", {"a": (math.inf,)}), ("neg_inf", {"k": -math.inf}),
        ("two", {"a": math.inf, "b": math.nan}), ("deep", nested), ("root_float", math.nan),
        ("int_key", {1: [math.inf]}),
    ]:
        case(f"ct._reject_non_finite_floats.{label}", lambda v=value: ct._reject_non_finite_floats(v, field="F.x"))
        case(f"ct._scan_for_non_finite.{label}",
             lambda v=value: ct._scan_for_non_finite(v, field="Field", path="root"))
    case("ct._reject_non_finite_floats.positional", lambda: ct._reject_non_finite_floats({}, "F"))
    cap = ct.MAX_TOOL_RESULT_IMAGES if hasattr(ct, "MAX_TOOL_RESULT_IMAGES") else 16
    for label, value in [("at_cap", list(range(cap))), ("over", list(range(cap + 1))), ("empty", ()),
                         ("gen_ok", "ab")]:
        case(f"ct._cap_tool_images.{label}", lambda v=value: ct._cap_tool_images(v, field="T.images"))
    same = (1, 2)
    case("ct._cap_tool_images.identity", lambda: ct._cap_tool_images(same, field="f") is same)
    case("ct._cap_tool_images.no_len", lambda: ct._cap_tool_images(5, field="f"))

    print(json.dumps(answers, sort_keys=True))


if __name__ == "__main__":
    main()
