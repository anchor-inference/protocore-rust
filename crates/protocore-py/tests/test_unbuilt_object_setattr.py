# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``object.__setattr__`` on an object of a subclass of a class that refuses names on its objects.

The pin's classes are plain classes, so a host's double that skips the
parent's ``__init__`` writes its own state with ``object.__setattr__(self,
...)`` (the pin's ``test_query_parallel_safe_tools.py`` does, on a
``ToolDispatcher``). CPython before 3.13 refuses that call on an object whose
class inherits a C-level ``tp_setattro`` ("can't apply this __setattr__"):
the refusing ``__setattr__`` of these classes is therefore a method of the
class, not the slot, and the write is the generic one on every interpreter.
An assignment through the class still refuses the names of the table.
``ContextManager`` keeps its slot: its ``__setattr__`` is older than these
and the gate's monkeypatch scanner reads it in the binding's source.
"""
from __future__ import annotations

from collections.abc import Callable
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.tool_roles import EMPTY_TOOL_ROLE_MAP
from protocore.providers.chain import ChainRung, ListProviderChain
from protocore.providers.context_window import ContextWindowResolver
from protocore.runtime.tool_dispatch import ToolDispatcher
from protocore.runtime.tool_permission import ToolPermissionGate
from protocore.runtime.tool_registry import ToolRegistry
from protocore.tests_support.adapters import InMemoryLLMProvider


def _double(base: type) -> type:
    class _Double(base):  # type: ignore[misc, valid-type]
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            object.__setattr__(self, "captured", None)
            object.__setattr__(self, "captured_id", 7)

    return _Double


#: Each class, a private name its table refuses on an object, and how to make
#: an object of a subclass of it.
_CLASSES: dict[str, tuple[type, str, Callable[[type], Any]]] = {
    "ToolDispatcher": (ToolDispatcher, "_post_tool_use", lambda cls: cls()),
    "ListProviderChain": (
        ListProviderChain,
        "_index",
        lambda cls: cls([ChainRung(name="a", model="m", provider=InMemoryLLMProvider())]),
    ),
    "ContextWindowResolver": (ContextWindowResolver, "_resolved", lambda cls: cls()),
}


@pytest.mark.parametrize("name", sorted(_CLASSES))
def test_object_setattr_on_a_subclass_object_is_the_generic_write(name: str) -> None:
    base, _, make = _CLASSES[name]
    obj = make(_double(base))
    assert obj.captured is None
    assert obj.captured_id == 7
    object.__setattr__(obj, "captured", "x")
    assert obj.captured == "x"
    object.__delattr__(obj, "captured")
    assert not hasattr(obj, "captured")


@pytest.mark.parametrize("name", sorted(_CLASSES))
def test_an_assignment_still_refuses_a_name_of_the_table(name: str) -> None:
    base, refused, make = _CLASSES[name]
    obj = make(_double(base))
    with pytest.raises(UnbuiltError, match=rf"{name}\.{refused} is not built yet"):
        setattr(obj, refused, None)
    obj.a_hosts_note = 1
    assert obj.a_hosts_note == 1
    del obj.a_hosts_note
    assert not hasattr(obj, "a_hosts_note")


@pytest.mark.parametrize("name", sorted(_CLASSES))
def test_the_helper_name_is_not_left_on_the_class(name: str) -> None:
    base, _, _ = _CLASSES[name]
    assert "__protocore_refusing_setattr__" not in vars(base)
    assert not hasattr(base, "__protocore_refusing_setattr__")
