# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The role sets of ``contracts.tool_roles`` and its two freezing helpers, against the pin."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest

SCRIPT = textwrap.dedent(
    """
    import json, sys
    if sys.argv[1] != "-":
        sys.path.insert(0, sys.argv[1])
    from protocore.contracts import tool_roles as t
    from protocore.contracts.tool_chunking import __name__ as chunking_name
    out = {}
    for name in ("WORKSPACE_MUTATION_ROLES", "BYTE_PRODUCING_ROLES", "WORKSPACE_INSPECTION_ROLES",
                 "REPEAT_SAFE_ROLES", "STATE_CHANGING_ROLES"):
        value = getattr(t, name)
        out[name] = [type(value).__name__, sorted(role.value for role in value),
                     all(type(role) is t.ToolRole for role in value),
                     all(role is t.ToolRole(role.value) for role in value)]
    out["same_object"] = t.BYTE_PRODUCING_ROLES is t.BYTE_PRODUCING_ROLES
    out["subset"] = t.BYTE_PRODUCING_ROLES <= t.WORKSPACE_MUTATION_ROLES
    roles = t._freeze_roles({"Read": [t.ToolRole.reads_path, t.ToolRole.reads_path], 3: ("writes_path",)})
    out["freeze_roles"] = [type(roles).__name__, {k: sorted(map(str, v)) for k, v in roles.items()},
                           [type(v).__name__ for v in roles.values()]]
    aliases = t._freeze_aliases({t.ToolArgumentSlot.path: ["file", "path", "file"], t.ToolArgumentSlot.url: ()})
    out["freeze_aliases"] = [type(aliases).__name__, {str(k): list(v) for k, v in aliases.items()},
                             [type(v).__name__ for v in aliases.values()]]
    for label, call in (("roles_edit", lambda: roles.__setitem__("x", 1)), ("aliases_edit", lambda: aliases.__setitem__("x", 1))):
        try:
            call()
            out[label] = "ok"
        except Exception as error:
            out[label] = type(error).__name__
    m = t.ToolRoleMap.declare({"Write": ["writes_path"]})
    out["declare"] = [type(m.roles).__name__, sorted(map(str, m.roles["Write"]))]
    print(json.dumps(out))
    """
)


def _pinned_tree() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    return root / "export" / "pinned" / fields["commit"].strip()


def _ask(tree: str) -> dict:
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    out = subprocess.run([sys.executable, "-P", "-c", SCRIPT, tree], capture_output=True, text=True, env=env)
    assert out.returncode == 0, out.stderr[-3000:]
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def answers() -> tuple[dict, dict]:
    return _ask(str(_pinned_tree())), _ask("-")


def test_the_role_sets_and_helpers_answer_as_the_pin_does(answers) -> None:
    pin, wheel = answers
    assert wheel == pin


def test_the_sets_are_frozensets_of_the_facades_members(answers) -> None:
    _, wheel = answers
    assert wheel["BYTE_PRODUCING_ROLES"][:2] == ["frozenset", ["appends_path", "writes_path"]]
    assert all(wheel[name][2] and wheel[name][3] for name in wheel if name.endswith("_ROLES"))


def test_tool_chunking_builds_on_them() -> None:
    import protocore.contracts.tool_chunking as chunking
    from protocore.contracts.tool_roles import BYTE_PRODUCING_ROLES

    assert chunking.BYTE_PRODUCING_ROLES is BYTE_PRODUCING_ROLES
