# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The registry keeps its tools in the order they were registered, as the pin's dict does.

A replacement of ``AnalyzedCatalogue`` the registry builds through is handed
the documents in that order (``AnalyzedCatalogue(tool_document(tool) for tool
in tools.values())``, ``tool_registry.py:483``), ``_snapshot()`` lists them so,
a tool registered again keeps its place and an unregistered one leaves the
others where they were (``dict.pop``). The same test passes on the pin.
"""
from __future__ import annotations

from collections.abc import Iterable
from types import SimpleNamespace
from typing import ClassVar

import pytest
from protocore.runtime import tool_registry
from protocore.runtime.tool_retrieval import AnalyzedCatalogue


def _tool(name: str) -> SimpleNamespace:
    definition = SimpleNamespace(description=f"{name.lower()} tool",
                                 parameters=SimpleNamespace(properties={}, required=[]))
    return SimpleNamespace(name=name, definition=definition, search_hint="", always_load=False)


class _Recording(AnalyzedCatalogue):
    given: ClassVar[list[list[str]]] = []
    last: ClassVar[object] = None

    def __init__(self, documents: Iterable[object]) -> None:
        documents = list(documents)
        type(self).given.append([document.name for document in documents])
        super().__init__(documents)
        type(self).last = self


@pytest.fixture
def recording(monkeypatch: pytest.MonkeyPatch) -> list[list[str]]:
    _Recording.given = []
    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", _Recording)
    return _Recording.given


def test_the_documents_come_in_registration_order(recording) -> None:
    registry = tool_registry.ToolRegistry([_tool(name) for name in ("Zulu", "Alpha", "Mike")])
    registry.register(_tool("Bravo"))
    registry.search("alpha", top_k=1)
    assert recording[-1] == ["Zulu", "Alpha", "Mike", "Bravo"]
    assert list(registry._snapshot()[1]) == ["Zulu", "Alpha", "Mike", "Bravo"]


def test_a_tool_registered_again_keeps_its_place_and_an_unregistered_one_leaves_the_order(recording) -> None:
    registry = tool_registry.ToolRegistry([_tool(name) for name in ("Zulu", "Alpha", "Mike", "Bravo")])
    registry.register(_tool("Alpha"))
    registry.unregister("Mike")
    registry.search("alpha", top_k=1)
    assert recording[-1] == ["Zulu", "Alpha", "Bravo"]
    # The catalogue itself sorts what it is given by name, on both sides.
    assert [document.name for document in _Recording.last.documents] == ["Alpha", "Bravo", "Zulu"]
