# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The extension publishes what it builds in one namespace per package module."""
from __future__ import annotations

import importlib
import subprocess
import sys

import protocore
import protocore._rs as _rs
import protocore.contracts.tool_roles as tool_roles


def test_a_module_imports_its_names_from_its_own_namespace():
    namespace = importlib.import_module("protocore._rs.contracts.tool_roles")
    assert namespace is sys.modules["protocore._rs.contracts.tool_roles"]
    assert namespace is _rs.contracts.tool_roles
    assert tool_roles.ToolRoleMap is namespace.ToolRoleMap
    assert tool_roles.EMPTY_TOOL_ROLE_MAP is namespace.EMPTY_TOOL_ROLE_MAP
    assert not hasattr(_rs, "ToolRoleMap")


def test_the_package_root_reads_the_extension_itself():
    assert protocore.__version__ == _rs.__version__


def test_a_namespace_imports_before_the_extension_was_imported():
    code = "from protocore._rs.contracts.tool_roles import ToolRoleMap; print(ToolRoleMap.__module__)"
    out = subprocess.run([sys.executable, "-P", "-c", code], capture_output=True, text=True, check=True)
    assert out.stdout.strip() == "protocore.contracts.tool_roles"
