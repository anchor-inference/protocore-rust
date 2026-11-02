# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native ToolRoleMap against the pin's own, declaration by declaration.

The pin's ``protocore/contracts/tool_roles.py`` imports nothing but the
standard library, so it is loaded here straight from the pinned checkout
under a private name and asked the same questions as the extension's map.
``PROTOCORE_PINNED_TREE`` names the checkout (the gate sets it); without it
the checkout of ``export/UPSTREAM``'s commit under ``export/pinned/`` is used.
"""
from __future__ import annotations

import copy
import importlib.util
import os
import sys
from pathlib import Path

import pytest

from protocore.contracts.tool_roles import (
    EMPTY_TOOL_ROLE_MAP,
    ToolArgumentSlot,
    ToolRole,
    ToolRoleMap,
    narrow_tool_capabilities,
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


@pytest.fixture(scope="module")
def ref():
    source = _pinned_tree() / "protocore" / "contracts" / "tool_roles.py"
    assert source.is_file(), f"the pin's tool_roles.py is not at {source}; set PROTOCORE_PINNED_TREE"
    spec = importlib.util.spec_from_file_location("_pinned_tool_roles", source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


ROLES = {
    "Read": ["reads_path"],
    "Write": ["writes_path"],
    "AppendFile": ["appends_path"],
    "Edit": ["edits_path"],
    "Grep": ["searches_workspace"],
    "Glob": ["searches_workspace"],
    "Bash": ["runs_shell"],
    "WebFetch": ["fetches_url"],
    "Agent": ["delegates_work", "never_delegated"],
    "ToolSearch": ["discovers_tools"],
}
ALIASES = {
    "path": ["path", "file_path", "path"],
    "content": ["content", "new_string", "text"],
    "shell_command": ["command", "cmd"],
}


def _build(module_roles, module_slots, cls):
    return cls.declare(
        {name: [module_roles(r) for r in held] for name, held in ROLES.items()},
        argument_aliases={module_slots(s): names for s, names in ALIASES.items()},
    )


def _values(obj):
    """A result with every enum member written as its value."""
    if isinstance(obj, (frozenset, set)):
        return frozenset(_values(x) for x in obj)
    if isinstance(obj, tuple):
        return tuple(_values(x) for x in obj)
    if hasattr(obj, "items"):
        return {_values(k): _values(v) for k, v in obj.items()}
    if isinstance(obj, str):
        return str.__str__(obj)
    return obj


@pytest.fixture
def pair(ref):
    native = _build(ToolRole, ToolArgumentSlot, ToolRoleMap)
    reference = _build(ref.ToolRole, ref.ToolArgumentSlot, ref.ToolRoleMap)
    return native, reference


def test_the_class_is_the_extensions() -> None:
    import protocore._rs as rs

    assert ToolRoleMap is rs.contracts.tool_roles.ToolRoleMap
    assert ToolRoleMap.__module__ == "protocore.contracts.tool_roles"


def test_the_mappings_read_the_same(pair, ref) -> None:
    native, reference = pair
    assert _values(native.roles) == _values(reference.roles)
    assert list(native.roles) == list(reference.roles)
    assert _values(native.argument_aliases) == _values(reference.argument_aliases)
    assert type(native.roles).__name__ == "mappingproxy"
    with pytest.raises(TypeError):
        native.roles["New"] = frozenset()  # type: ignore[index]
    assert native.roles["Read"] == frozenset({ToolRole.reads_path})
    assert all(isinstance(r, ToolRole) for held in native.roles.values() for r in held)


@pytest.mark.parametrize("name", [*ROLES, "Missing", "", None])
def test_every_question_about_a_name(pair, ref, name) -> None:
    native, reference = pair
    assert _values(native.roles_of(name)) == _values(reference.roles_of(name))
    for value in [r.value for r in ref.ToolRole]:
        assert native.has_role(name, ToolRole(value)) == reference.has_role(name, ref.ToolRole(value))
    asked = [ToolRole.runs_shell, ToolRole.reads_path]
    assert native.has_any_role(name, asked) == reference.has_any_role(name, [ref.ToolRole(r.value) for r in asked])


@pytest.mark.parametrize("value", [r.value for r in ToolRole])
def test_every_question_about_a_role(pair, ref, value) -> None:
    native, reference = pair
    assert native.names_with(ToolRole(value)) == reference.names_with(ref.ToolRole(value))
    assert native.sole_name(ToolRole(value)) == reference.sole_name(ref.ToolRole(value))


def test_names_with_several_roles_and_none(pair, ref) -> None:
    native, reference = pair
    assert native.names_with() == reference.names_with() == frozenset()
    assert native.names_with(ToolRole.reads_path, ToolRole.runs_shell) == reference.names_with(
        ref.ToolRole.reads_path, ref.ToolRole.runs_shell
    )


@pytest.mark.parametrize("value", [s.value for s in ToolArgumentSlot])
def test_aliases(pair, ref, value) -> None:
    native, reference = pair
    assert native.aliases(ToolArgumentSlot(value)) == reference.aliases(ref.ToolArgumentSlot(value))


def test_with_tool(pair, ref) -> None:
    native, reference = pair
    n = native.with_tool("Read", ToolRole.searches_workspace).with_tool("New", ToolRole.runs_shell)
    r = reference.with_tool("Read", ref.ToolRole.searches_workspace).with_tool("New", ref.ToolRole.runs_shell)
    assert _values(n.roles) == _values(r.roles)
    assert list(n.roles) == list(r.roles)
    assert _values(n.argument_aliases) == _values(r.argument_aliases)
    assert _values(native.roles) == _values(reference.roles), "the original map is unchanged"


def test_truth_equality_and_hash(pair, ref) -> None:
    native, reference = pair
    assert bool(native) is bool(reference) is True
    assert bool(ToolRoleMap()) is bool(ref.ToolRoleMap()) is False
    assert bool(EMPTY_TOOL_ROLE_MAP) is bool(ref.EMPTY_TOOL_ROLE_MAP) is False
    assert ToolRoleMap.declare() == EMPTY_TOOL_ROLE_MAP
    assert native == _build(ToolRole, ToolArgumentSlot, ToolRoleMap)
    assert native != EMPTY_TOOL_ROLE_MAP
    assert native != "not a map"
    with pytest.raises(TypeError):
        hash(reference)
    with pytest.raises(TypeError):
        hash(native)
    with pytest.raises(AttributeError):
        native.roles = {}  # type: ignore[misc]


def test_declare_takes_text_values_and_refuses_what_is_not_a_role() -> None:
    by_value = ToolRoleMap.declare({"Read": ["reads_path"]}, argument_aliases={"path": ("p",)})
    assert by_value.roles_of("Read") == frozenset({ToolRole.reads_path})
    assert by_value.aliases(ToolArgumentSlot.path) == ("p",)
    with pytest.raises(ValueError):
        ToolRoleMap.declare({"Read": ["not_a_role"]})
    with pytest.raises(ValueError):
        ToolRoleMap.declare({}, argument_aliases={"not_a_slot": ["x"]})


def test_narrow_tool_capabilities(pair, ref) -> None:
    native, reference = pair
    offered = ["Read", "Agent", "Bash", "Other"]
    assert narrow_tool_capabilities(offered, roles=native) == ref.narrow_tool_capabilities(
        offered, roles=reference
    )
    assert narrow_tool_capabilities(offered, roles=native, withhold=(ToolRole.runs_shell,)) == (
        ref.narrow_tool_capabilities(offered, roles=reference, withhold=(ref.ToolRole.runs_shell,))
    )


def test_a_shallow_copy_keeps_the_map(pair) -> None:
    # Only the shallow copy: the reference's map holds mappingproxy objects,
    # so deepcopy and pickle raise TypeError there, and nothing may rest on
    # either working here.
    native, reference = pair
    assert copy.copy(native) == native
    assert copy.copy(reference) == reference


def test_repr_reads_like_the_reference(pair, ref) -> None:
    native, reference = pair
    assert repr(native).startswith("ToolRoleMap(roles=mappingproxy({'Read': frozenset({<ToolRole.reads_path")
    assert repr(ToolRoleMap()) == repr(ref.ToolRoleMap()) == (
        "ToolRoleMap(roles=mappingproxy({}), argument_aliases=mappingproxy({}))"
    )
