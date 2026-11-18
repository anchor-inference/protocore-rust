# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A host's subclass of ``ToolDispatcher`` that has an ``__init__`` of its own.

The pin's ``ToolDispatcher.__init__`` binds its keyword-only arguments and
assigns the attributes (``tool_dispatch.py:834-859``), so a subclass takes
arguments of its own and passes the rest up with
``super().__init__(registry=..., permission_gate=...)``, and may assign an
attribute itself. The same test passes on the pin.
"""
from __future__ import annotations

import pytest

from protocore.contracts.tool_roles import EMPTY_TOOL_ROLE_MAP, ToolRoleMap
from protocore.runtime.tool_dispatch import ToolDispatcher


class _Registry:
    pass


class _Gate:
    pass


class Labelled(ToolDispatcher):
    def __init__(self, *, registry, permission_gate, label: str, **rest) -> None:
        super().__init__(registry=registry, permission_gate=permission_gate, **rest)
        self.label = label


def test_super_init_assigns_what_it_is_given() -> None:
    registry, gate, store = _Registry(), _Gate(), object()
    made = Labelled(registry=registry, permission_gate=gate, label="x", blob_store=store)
    assert made.label == "x"
    assert made._registry is registry
    assert made._gate is gate
    assert made._blob_store is store
    assert made._hooks is None
    assert made._tool_error_counter is None
    assert made._resilience_classifier is None
    assert made._roles is EMPTY_TOOL_ROLE_MAP
    assert isinstance(made, ToolDispatcher)


def test_super_init_binds_by_the_pin_s_signature() -> None:
    class Short(ToolDispatcher):
        def __init__(self, registry) -> None:
            super().__init__(registry=registry)

    with pytest.raises(TypeError) as caught:
        Short(_Registry())
    assert str(caught.value) == (
        "ToolDispatcher.__init__() missing 1 required keyword-only argument: 'permission_gate'")


def test_a_subclass_assigns_an_attribute_itself() -> None:
    roles = ToolRoleMap({})

    class Roled(ToolDispatcher):
        def __init__(self, *, registry, permission_gate) -> None:
            super().__init__(registry=registry, permission_gate=permission_gate)
            self._roles = roles

    made = Roled(registry=_Registry(), permission_gate=_Gate())
    assert made._roles is roles


def test_a_subclass_without_init_takes_the_pin_s_keywords() -> None:
    class Plain(ToolDispatcher):
        pass

    registry = _Registry()
    made = Plain(registry=registry, permission_gate=_Gate())
    assert made._registry is registry
    with pytest.raises(TypeError):
        Plain(registry=registry)
