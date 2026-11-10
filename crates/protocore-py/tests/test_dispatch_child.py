# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel's child-capability narrowing against the pin's, over one grid."""
from __future__ import annotations

import itertools

from protocore.contracts.tool_roles import ToolRole, ToolRoleMap
from protocore.contracts.types import SubagentDef
from protocore.runtime import child_capabilities as ours

from test_dispatch_permission import _load

PIN = _load("runtime/child_capabilities.py")

ROLES = ToolRoleMap.declare(
    {"Agent": [ToolRole.delegates_work], "Secret": [ToolRole.never_delegated], "Read": [ToolRole.reads_path]}
)
ORDER = ("ask", "plan", "locked")


def _fields(caps):
    return (frozenset(caps.tools), caps.permission_mode, caps.depth, caps.may_spawn)


def test_every_narrowing_of_the_grid_is_the_pins() -> None:
    tool_sets = [frozenset(), frozenset({"Read", "Agent", "Secret", "Bash"})]
    whitelists = [[], ["Read", "Agent", "Write"], ["Secret"]]
    blocked = [[], ["Bash", "Agent"]]
    modes = ["", "ask", "locked", "yolo"]
    for tools, white, block, parent_mode, child_mode, depth, max_depth, roles in itertools.product(
        tool_sets, whitelists, blocked, modes, modes, (0, 2), (0, 1, 3), (ROLES,)
    ):
        definition = SubagentDef(
            id="a", tenant_id="t", name="n", description="d", system_prompt="s",
            tool_whitelist=white, blocked_tools=block, permission_mode=child_mode,
        )
        mine = ours.narrow_child_capabilities(
            ours.ParentCapabilities(tools=tools, permission_mode=parent_mode, depth=depth),
            definition, roles=roles, max_depth=max_depth, permission_mode_order=ORDER,
        )
        theirs = PIN.narrow_child_capabilities(
            PIN.ParentCapabilities(tools=tools, permission_mode=parent_mode, depth=depth),
            definition, roles=roles, max_depth=max_depth, permission_mode_order=ORDER,
        )
        assert _fields(mine) == _fields(theirs), (tools, white, block, parent_mode, child_mode, depth, max_depth)


def test_the_dataclasses_are_the_pins() -> None:
    assert repr(ours.ChildCapabilities()) == repr(PIN.ChildCapabilities())
    assert ours.ParentCapabilities() == ours.ParentCapabilities(tools=frozenset(), permission_mode="", depth=0)
    assert ours._UNBOUNDED_DEPTH == PIN._UNBOUNDED_DEPTH == 0
