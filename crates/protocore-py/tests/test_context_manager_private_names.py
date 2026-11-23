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


_EXPORTS = """
import json, sys
if len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])
import protocore.runtime.context as context
def plain(value):
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    if isinstance(value, tuple):
        return [plain(v) for v in value]
    return None
print(json.dumps({
    name: [getattr(value, "__module__", None), getattr(value, "__qualname__", None), plain(value)]
    for name in context.__all__
    for value in [getattr(context, name)]
}))
"""


def test_the_package_exports_what_the_pins_package_exports() -> None:
    # The facade's package is generated from the pin's, so the list of names
    # and an identity with what the pin's own imports find say little: every
    # name must also be the pin's object by where it is defined (module and
    # qualified name) or, for a constant, by value.
    import json
    import os
    import subprocess

    import protocore.runtime.context as context
    from test_ctx_remask import _reference_python

    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}

    def exports(python: str, *args: str) -> dict:
        out = subprocess.run([python, "-P", "-c", _EXPORTS, *args], capture_output=True, text=True, env=env)
        assert out.returncode == 0, out.stderr[-4000:]
        return json.loads(out.stdout)

    pin = exports(_reference_python(), str(_pinned_tree()))
    wheel = exports(sys.executable)
    assert list(wheel) == list(pin) == list(context.__all__)
    for name in pin:
        # A native function or class is defined in the extension's module of
        # the same path (`protocore._rs.<module>`).
        module, qualname, value = wheel[name]
        if module is not None and module.startswith("protocore._rs."):
            module = "protocore." + module.removeprefix("protocore._rs.")
        assert [module, qualname, value] == pin[name], name


def test_the_managers_logger_is_the_pins() -> None:
    # The pin's module is loaded under a private name, so its logger is named
    # after that; the pin names it after its module (``get_logger(__name__)``).
    assert isinstance(manager._logger, logging.Logger)
    assert manager._logger.name == "protocore.runtime.context.manager"
    assert manager._logger is logging.getLogger("protocore.runtime.context.manager")
