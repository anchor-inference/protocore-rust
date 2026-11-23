# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session memory and session seeding as the pin's own modules, and the manager's logger against the pin's.

Both are library code a host calls between runs; the facade keeps the pin's
files byte for byte and the extension builds none of their names.
"""
from __future__ import annotations

import importlib
import inspect
import logging
import sys
from pathlib import Path

import pytest

import protocore.runtime.context.manager as manager
import protocore.runtime.context.session_memory as session_memory
import protocore.runtime.context.session_seed as session_seed

from test_ctx_values import _pinned_tree


@pytest.mark.parametrize("module", [session_memory, session_seed], ids=["session_memory", "session_seed"])
def test_the_module_is_the_pins_file(module) -> None:
    name = module.__name__.rsplit(".", 1)[1]
    pin = _pinned_tree() / "protocore" / "runtime" / "context" / f"{name}.py"
    assert Path(module.__file__).read_bytes() == pin.read_bytes()


def test_the_classes_and_functions_are_the_pins_python() -> None:
    # A class or function the extension builds has no Python code object.
    for cls in (session_memory.ArtifactLedger, session_memory.SessionMemory, session_memory.FoldResult):
        assert inspect.isfunction(cls.__init__), cls.__name__
    for cls in (session_seed.SeedCache, session_seed.SessionSeed, session_seed.FoldPlan):
        assert inspect.isfunction(cls.__init__), cls.__name__
    for module in (session_memory, session_seed):
        for name, value in vars(module).items():
            if callable(value) and getattr(value, "__module__", None) == module.__name__ \
                    and not inspect.isclass(value):
                assert inspect.isfunction(value), name


@pytest.mark.parametrize("name", ["session_memory", "session_seed"])
def test_the_extension_builds_no_name_of_the_module(name: str) -> None:
    assert f"protocore._rs.runtime.context.{name}" not in sys.modules
    with pytest.raises(ModuleNotFoundError):
        importlib.import_module(f"protocore._rs.runtime.context.{name}")


def test_the_package_exports_what_the_pins_package_exports() -> None:
    import protocore.runtime.context as context

    pin = _pinned_tree() / "protocore" / "runtime" / "context" / "__init__.py"
    namespace: dict = {}
    tree = compile(pin.read_text(encoding="utf-8"), str(pin), "exec")
    exec(tree, namespace)  # the pin's package imports from the facade's modules here
    assert context.__all__ == namespace["__all__"]
    for name in context.__all__:
        assert getattr(context, name) is namespace[name], name


def test_the_managers_logger_is_the_pins() -> None:
    # The pin's module is loaded under a private name, so its logger is named
    # after that; the pin names it after its module (``get_logger(__name__)``).
    assert isinstance(manager._logger, logging.Logger)
    assert manager._logger.name == "protocore.runtime.context.manager"
    assert manager._logger is logging.getLogger("protocore.runtime.context.manager")
