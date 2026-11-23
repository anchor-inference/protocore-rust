# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Session memory as the pin's own module, and the manager's logger against the pin's.

Session memory is library code a host calls between runs; the facade keeps
the pin's file byte for byte and the extension builds none of its names.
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

from test_ctx_values import _pinned_tree


def test_session_memory_is_the_pins_file() -> None:
    pin = _pinned_tree() / "protocore" / "runtime" / "context" / "session_memory.py"
    assert Path(session_memory.__file__).read_bytes() == pin.read_bytes()


def test_session_memory_classes_and_functions_are_the_pins_python() -> None:
    # A class or function the extension builds has no Python code object.
    for cls in (session_memory.ArtifactLedger, session_memory.SessionMemory, session_memory.FoldResult):
        assert inspect.isfunction(cls.__init__), cls.__name__
    for name, value in vars(session_memory).items():
        if callable(value) and getattr(value, "__module__", None) == session_memory.__name__ \
                and not inspect.isclass(value):
            assert inspect.isfunction(value), name


def test_the_extension_builds_no_name_of_session_memory() -> None:
    assert "protocore._rs.runtime.context.session_memory" not in sys.modules
    with pytest.raises(ModuleNotFoundError):
        importlib.import_module("protocore._rs.runtime.context.session_memory")


def test_the_managers_logger_is_the_pins() -> None:
    # The pin's module is loaded under a private name, so its logger is named
    # after that; the pin names it after its module (``get_logger(__name__)``).
    assert isinstance(manager._logger, logging.Logger)
    assert manager._logger.name == "protocore.runtime.context.manager"
    assert manager._logger is logging.getLogger("protocore.runtime.context.manager")
