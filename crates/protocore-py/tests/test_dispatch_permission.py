# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel's permission gate and session grants against the pin's.

The pin's ``runtime/tool_permission.py`` and ``runtime/permission_widen.py``
are loaded from the pinned checkout under private names
(``PROTOCORE_PINNED_TREE``, or the checkout of ``export/UPSTREAM``'s commit
under ``export/pinned/``); both run over the wheel's contracts, so the two
gates see the same tools, arguments, policies and hook answers, and must
decide alike: outcome, reason, stage, the hook's input copy and token, and the
exception when the pin raises one.
"""
from __future__ import annotations

import asyncio
import importlib.util
import itertools
import os
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

from protocore.contracts.hooks import HookActionKind, HookResult
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.contracts.tool_roles import ToolArgumentSlot, ToolRole, ToolRoleMap
from protocore.contracts.tools import ToolContext
from protocore.runtime import permission_widen as widen
from protocore.runtime import tool_permission as gate


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _load(relative: str):
    source = _pinned_tree() / "protocore" / relative
    assert source.is_file(), f"the pin's {relative} is not at {source}; set PROTOCORE_PINNED_TREE"
    name = "_pinned_dispatch_" + relative.replace("/", "_").removesuffix(".py")
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


PIN_WIDEN = _load("runtime/permission_widen.py")
PIN_GATE = _load("runtime/tool_permission.py")


def test_the_names_are_the_extensions() -> None:
    import protocore._rs as rs

    assert gate.ToolPermissionGate is rs.runtime.tool_permission.ToolPermissionGate
    assert widen.CommandGrant is rs.runtime.permission_widen.CommandGrant
    assert gate.ToolPermissionGate.__module__ == "protocore.runtime.tool_permission"


# --- session grants ----------------------------------------------------------

COMMANDS = [
    "", "   ", "ls", " ls -la ", "ls\t-la\n", "git status", "git  status -s", "git",
    "docker ps", "a|b", "a && b", "echo $HOME", "FOO=1 ls", "FOO= ls", "_x=1", "1X=2 ls",
    "rm -rf /", "kubectl get pods", "npm\u00a0run build", "ls\u2003-la", "cat <(x)", "x;y",
    "é=1 ls", "tmux new -s x",
]


@dataclass
class RC:
    permission_widening_multiplexer_verbs: str = "git, docker ,kubectl,npm,"
    permission_widening_enabled: bool = True


def _outcome(call):
    try:
        return ("ok", call())
    except Exception as exc:  # noqa: BLE001 - the exception is the answer
        return ("raise", type(exc).__name__, str(exc))


def _grant(value):
    return (value.kind, value.value) if hasattr(value, "kind") else value


def test_metachars_previews_and_widening_match_the_pin() -> None:
    rc = RC()
    for command in COMMANDS:
        assert widen.has_metachar_or_env(command) == PIN_WIDEN.has_metachar_or_env(command), command
        assert _grant(widen.preview_widen(command, rc)) == _grant(PIN_WIDEN.preview_widen(command, rc)), command
        for kind in ("exact", "program", "multiplexer_verb", "other"):
            ours = _outcome(lambda: [_grant(g) for g in widen.apply_widen([], command, kind=kind, rc=rc)])
            theirs = _outcome(lambda: [_grant(g) for g in PIN_WIDEN.apply_widen([], command, kind=kind, rc=rc)])
            assert ours == theirs, (command, kind)
    off = RC(permission_widening_enabled=False)
    assert _outcome(lambda: widen.apply_widen([], "ls", kind="exact", rc=off)) == _outcome(
        lambda: PIN_WIDEN.apply_widen([], "ls", kind="exact", rc=off)
    )


GRANTS = [
    ("exact", "ls -la"), ("exact", "git status"), ("program", "ls"), ("program", "git"),
    ("multiplexer_verb", "git status"), ("multiplexer_verb", "git"), ("multiplexer_verb", ""),
    ("multiplexer_verb", "docker  ps extra"), ("bogus", "ls"),
]


def test_grant_matching_matches_the_pin_errors_included() -> None:
    for (kind, value), command in itertools.product(GRANTS, COMMANDS):
        ours = _outcome(lambda: widen.grant_covers(widen.CommandGrant(kind, value), command))
        theirs = _outcome(lambda: PIN_WIDEN.grant_covers(PIN_WIDEN.CommandGrant(kind, value), command))
        assert ours == theirs, (kind, value, command)


def test_command_grant_is_the_pins_dataclass() -> None:
    grant = widen.CommandGrant("program", "ls")
    assert grant.to_dict() == {"kind": "program", "value": "ls"}
    assert widen.CommandGrant.from_dict({"kind": "weird", "value": 3}) == widen.CommandGrant("exact", "3")
    assert widen.CommandGrant.from_dict({}) == widen.CommandGrant("exact", "")
    assert repr(grant) == repr(PIN_WIDEN.CommandGrant("program", "ls"))
    assert hash(grant) == hash(widen.CommandGrant("program", "ls"))
    with pytest.raises(Exception, match="cannot assign"):
        grant.kind = "exact"  # type: ignore[misc]


# --- the gate ----------------------------------------------------------------

ROLES = ToolRoleMap.declare(
    {
        "Bash": [ToolRole.runs_shell],
        "WebFetch": [ToolRole.fetches_url],
        "Write": [ToolRole.writes_path],
        "Read": [ToolRole.reads_path],
        "Agent": [ToolRole.delegates_work, ToolRole.never_delegated],
    },
    argument_aliases={
        ToolArgumentSlot.path: ["path", "file_path"],
        ToolArgumentSlot.shell_command: ["command", "cmd"],
        ToolArgumentSlot.url: ["url"],
    },
)
BARE = ToolRoleMap.declare({"Bash": [ToolRole.runs_shell], "WebFetch": [ToolRole.fetches_url]})


@dataclass
class Tool:
    name: str
    side_effect_class: Any = None


class Hooks:
    def __init__(self, answer: Any) -> None:
        self.answer = answer
        self.calls: list[tuple] = []

    async def invoke(self, event, payload, tenant_id):  # type: ignore[no-untyped-def]
        self.calls.append((event, dict(payload), tenant_id))
        if isinstance(self.answer, BaseException):
            raise self.answer
        return self.answer


URLS = [
    "https://api.example.com/x", "https://API.Example.COM", "http://u:p@evil.com:8/",
    "evil.com/path", "https:///nohost", "//evil.com", "ftp://[::1]/", "http://[::1/",
    "http://::1]/", "http://пример.рф/", "http://a%ZZ/", "  \thttps://api.example.com",
    "https://api.example.com.evil.com",
]

TOOLS = [Tool("Bash"), Tool("WebFetch"), Tool("Write"), Tool("Read"), Tool("Agent"),
         Tool("Custom", side_effect_class="sandbox"), Tool("Odd", side_effect_class=3)]

ARGUMENTS = [
    {}, {"command": "rm -rf /"}, {"cmd": "echo hi"}, {"command": ""}, {"command": 3},
    {"path": "/etc/passwd"}, {"file_path": "/home/x", "path": "/etc"}, {"path": "/etcetera"},
    *({"url": url} for url in URLS),
]

VISIBILITY = [
    ToolVisibilityPolicy(),
    ToolVisibilityPolicy(blocked={"Bash"}),
    ToolVisibilityPolicy(visible={"Read"}, pinned={"Write"}, forced_pinned=frozenset({"Bash"})),
]

HOOK_ANSWERS = [
    None,
    HookResult(action=HookActionKind.DENY, reason="no"),
    HookResult(action=HookActionKind.DENY),
    HookResult(action=HookActionKind.MODIFY, modifications={"tool_input": {"v": 1}}),
    HookResult(action=HookActionKind.MODIFY, modifications={"tool_input": "x"}, reason="r"),
    HookResult(modifications={"requires_approval": True, "approval_token": "tok"}, reason="wait"),
    HookResult(modifications={"requires_approval": 1, "approval_token": 7}),
    RuntimeError("hook crashed"),
]


def _policies(module):
    return [
        module.HttpDnsAllowlistPolicy(
            allowed_hosts=frozenset({"API.example.com", "evil.com"}),
            blocked_hosts=frozenset({"EVIL.com"}),
            roles=ROLES,
        ),
        module.WorkspacePathPolicy(denied_path_prefixes=frozenset({"/etc/"}), roles=ROLES),
    ]


async def _decide(module, roles, tool, arguments, visibility, whitelist, child_run, answer, skip):
    gate_ = module.ToolPermissionGate(roles=roles)
    for policy in _policies(module):
        gate_.register_policy(policy)
    hooks = None if answer is None else Hooks(answer)

    try:
        decision = await gate_.check(
            tool=tool, arguments=arguments, ctx=ToolContext(run_id="r", tenant_id="t", session_id="s"),
            visibility_policy=visibility, subagent_whitelist=whitelist, child_run=child_run,
            hook_manager=hooks, skip_pre_tool_approval=skip,
        )
    except Exception as exc:  # noqa: BLE001 - the exception is the answer
        return ("raise", type(exc).__name__)
    calls = [] if hooks is None else [(str(e), p, t) for e, p, t in hooks.calls]
    return (str(decision.outcome), decision.reason, str(decision.stage), decision.modified_input,
            decision.approval_token, calls)


def test_every_decision_of_the_pins_gate_is_the_wheels() -> None:
    asyncio.run(_every_decision())


async def _every_decision() -> None:
    wrong = []
    cases = 0
    for roles, tool, arguments, visibility in itertools.product(
        (ROLES, BARE), TOOLS, ARGUMENTS, VISIBILITY
    ):
        for whitelist, child_run, answer, skip in (
            (None, False, None, False),
            (["Read"], False, None, False),
            ([], True, None, False),
            *((None, False, a, False) for a in HOOK_ANSWERS[1:]),
            (None, False, HOOK_ANSWERS[5], True),
        ):
            cases += 1
            ours = await _decide(gate, roles, tool, arguments, visibility, whitelist, child_run, answer, skip)
            theirs = await _decide(PIN_GATE, roles, tool, arguments, visibility, whitelist, child_run, answer, skip)
            if ours != theirs:
                wrong.append((tool, arguments, visibility, whitelist, child_run, answer, ours, theirs))
    assert cases > 5000
    assert not wrong, f"{len(wrong)} of {cases} differ, e.g. {wrong[:3]}"


def test_an_empty_policy_list_is_none_and_none_is_the_defaults() -> None:
    assert gate.ToolPermissionGate(policies=[], roles=ROLES)._policies == []
    defaults = gate.ToolPermissionGate(roles=ROLES)._policies
    assert [type(p).__name__ for p in defaults] == ["ShellSafetyPolicyAdapter"]
    assert defaults[0].roles is ROLES


def test_the_host_allowlist_lowercases_its_sets() -> None:
    policy = gate.HttpDnsAllowlistPolicy(allowed_hosts=frozenset({"A.COM"}), blocked_hosts={"B.Org"})
    assert policy.allowed_hosts == frozenset({"a.com"})
    assert policy.blocked_hosts == frozenset({"b.org"})
    assert repr(policy) == repr(PIN_GATE.HttpDnsAllowlistPolicy(allowed_hosts=frozenset({"A.COM"}),
                                                                 blocked_hosts={"B.Org"}))


def test_classify_and_side_effect_classes() -> None:
    ours = gate.ToolPermissionGate(roles=ROLES)
    theirs = PIN_GATE.ToolPermissionGate(roles=ROLES)
    ours.set_side_effect_class("Read", "http")
    theirs.set_side_effect_class("Read", "http")
    for tool in TOOLS:
        assert ours.classify(tool) == theirs.classify(tool), tool
    for held in ([], [ToolRole.runs_shell, ToolRole.fetches_url], [ToolRole.edits_path], ["fetches_url"]):
        assert gate.side_effect_class_for_roles(frozenset(held)) == PIN_GATE.side_effect_class_for_roles(
            frozenset(held)
        )


def test_an_undeclared_spelling_warns_once(caplog: pytest.LogCaptureFixture) -> None:
    gate._warned_undeclared_slots.clear()
    gate_ = gate.ToolPermissionGate(roles=BARE)
    ctx = ToolContext(run_id="r", tenant_id="t", session_id="s")
    caplog.set_level("WARNING", logger="protocore.runtime.tool_permission")
    for _ in range(2):
        asyncio.run(gate_.check(tool=Tool("Bash"), arguments={"command": "ls"}, ctx=ctx,
                                visibility_policy=ToolVisibilityPolicy()))
    records = [r for r in caplog.records if r.name == "protocore.runtime.tool_permission"]
    assert len(records) == 1
    assert records[0].getMessage().startswith("shell deny patterns cannot run for 'Bash'")
