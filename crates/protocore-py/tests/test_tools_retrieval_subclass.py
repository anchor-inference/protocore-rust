# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Subclasses of the retrieval classes the native ones cannot honour.

A native ``AnalyzedCatalogue``, ``ToolIndex`` or ``Lexicon`` is built by its
``__new__`` from the constructor's arguments. A subclass that passes other
arguments up to ``super().__init__`` (the documents filtered, other settings)
would be built from the originals; a ``ToolIndex`` or catalogue subclass that
replaces a member the registry uses (``rank``, ``fallback``, ...) would never
be called by the registry, which ranks with the crate's code. Both are
refused with ``UnbuiltError``; a subclass that only counts or wraps the
construction is built as before.
"""
from __future__ import annotations

import dataclasses
from collections.abc import Iterable
from types import SimpleNamespace
from typing import Any

import pytest

from protocore._rs import UnbuiltError
from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_retrieval import RetrievalSettings, ToolDocument
from protocore.runtime import tool_registry
from protocore.runtime.tool_retrieval import AnalyzedCatalogue, Lexicon, ToolIndex


def _tool(name: str, description: str) -> SimpleNamespace:
    definition = SimpleNamespace(description=description, parameters=SimpleNamespace(properties={}, required=[]))
    return SimpleNamespace(name=name, definition=definition, search_hint="", always_load=False)


def _registry(*names: str) -> tool_registry.ToolRegistry:
    return tool_registry.ToolRegistry([_tool(name, f"{name.lower()} tool") for name in names])


def _documents(*names: str) -> list[ToolDocument]:
    return [ToolDocument(name=name, description=f"{name.lower()} tool", search_hint="", parameters="") for name in names]


def test_a_catalogue_that_filters_its_documents_before_super_init_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    class OnlyAlpha(AnalyzedCatalogue):
        def __init__(self, documents: Iterable[Any]) -> None:
            super().__init__([document for document in documents if document.name == "Alpha"])

    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", OnlyAlpha)
    with pytest.raises(UnbuiltError, match="documents"):
        _registry("Alpha", "Bravo").search("bravo", top_k=2)
    with pytest.raises(UnbuiltError, match="OnlyAlpha"):
        OnlyAlpha(_documents("Alpha", "Bravo"))


def test_an_index_that_replaces_rank_is_refused_by_the_registry(monkeypatch: pytest.MonkeyPatch) -> None:
    class NeverRanks(ToolIndex):
        def rank(self, *args: Any, **kwargs: Any) -> list[str]:  # noqa: ARG002
            return []

    monkeypatch.setattr(tool_registry, "ToolIndex", NeverRanks)
    with pytest.raises(UnbuiltError, match="rank"):
        _registry("Alpha", "Bravo").search("bravo", top_k=1)


@pytest.mark.parametrize("member", ["fallback", "documents", "names", "scores", "weighted_query"])
def test_an_index_that_replaces_a_member_the_ranking_reads_is_refused(
    monkeypatch: pytest.MonkeyPatch, member: str
) -> None:
    Replaced = type("Replaced", (ToolIndex,), {member: lambda self, *a, **k: None})
    monkeypatch.setattr(tool_registry, "ToolIndex", Replaced)
    with pytest.raises(UnbuiltError, match=member):
        _registry("Alpha").search("alpha", top_k=1)


def test_a_catalogue_that_replaces_its_fallback_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    class OwnFallback(AnalyzedCatalogue):
        def fallback(self, query: str, limit: int, allowed: Any) -> list[str]:  # noqa: ARG002
            return []

    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", OwnFallback)
    with pytest.raises(UnbuiltError, match="fallback"):
        _registry("Alpha").search("alpha", top_k=1)


def test_an_index_given_other_settings_by_its_subclass_is_refused() -> None:
    catalogue = AnalyzedCatalogue(_documents("Alpha"))

    class Retuned(ToolIndex):
        def __init__(self, catalogue: Any, settings: RetrievalSettings, lexicon: Any) -> None:
            super().__init__(catalogue, dataclasses.replace(settings, bm25_k1=settings.bm25_k1 + 1), lexicon)

    with pytest.raises(UnbuiltError, match="settings"):
        Retuned(catalogue, RetrievalSettings.from_constants(LoopConstants()), None)


def test_a_lexicon_given_other_expansions_by_its_subclass_is_refused() -> None:
    class Extended(Lexicon):
        def __init__(self, expansions: dict[str, tuple[str, ...]]) -> None:
            super().__init__({**expansions, "папка": ("folder",)})

    with pytest.raises(UnbuiltError, match="expansions"):
        Extended({"файл": ("file",)})


def test_subclasses_that_pass_up_what_they_got_are_built_as_before(monkeypatch: pytest.MonkeyPatch) -> None:
    built: list[str] = []

    class CountingCatalogue(AnalyzedCatalogue):
        def __init__(self, documents: Iterable[Any]) -> None:
            built.append("catalogue")
            super().__init__(documents)

    class CountingIndex(ToolIndex):
        def __init__(self, catalogue: Any, settings: Any, lexicon: Any) -> None:
            built.append("index")
            super().__init__(catalogue, settings, lexicon)

    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", CountingCatalogue)
    monkeypatch.setattr(tool_registry, "ToolIndex", CountingIndex)
    assert [tool.name for tool in _registry("Alpha", "Bravo").search("bravo", top_k=1)] == ["Bravo"]
    assert built == ["catalogue", "index"]
    # A generator the native __new__ consumed is passed up as it is.
    documents = (document for document in _documents("Bravo", "Alpha"))
    assert CountingCatalogue(documents).names == ("Alpha", "Bravo")
