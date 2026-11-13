# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the registry builds, how often, and through which names.

The reference's registry makes its catalogue and its indexes with the
``AnalyzedCatalogue`` and ``ToolIndex`` names of ``protocore.runtime.tool_registry``
and its bundled lexicon with ``Lexicon.from_translations``; a host that
replaces any of them sees the registry call the replacement once per build.
These tests hold the binding to that: the counts, the cache bound, the
arguments a replacement receives, and an error from one coming out of the
search that needed the build.
"""
from __future__ import annotations

import dataclasses
from collections.abc import Iterable
from types import SimpleNamespace
from typing import ClassVar

import pytest
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.runtime import tool_registry, tool_retrieval
from protocore.runtime.tool_retrieval import AnalyzedCatalogue, Lexicon, ToolIndex


def _tool(name: str, description: str) -> SimpleNamespace:
    definition = SimpleNamespace(description=description, parameters=SimpleNamespace(properties={}, required=[]))
    return SimpleNamespace(name=name, definition=definition, search_hint="", always_load=False)


def _registry(*names: str, **options: object) -> tool_registry.ToolRegistry:
    return tool_registry.ToolRegistry([_tool(name, f"{name.lower()} tool") for name in names], **options)


class _CountingCatalogue(AnalyzedCatalogue):
    builds = 0
    given: ClassVar[list[object]] = []

    def __init__(self, documents: Iterable[object]) -> None:
        type(self).builds += 1
        type(self).given.append(list(documents))
        super().__init__(documents)


class _CountingIndex(ToolIndex):
    builds = 0
    args: ClassVar[list[tuple[object, object, object]]] = []

    def __init__(self, catalogue: object, settings: object, lexicon: object) -> None:
        type(self).builds += 1
        type(self).args.append((catalogue, settings, lexicon))
        super().__init__(catalogue, settings, lexicon)


@pytest.fixture
def counting(monkeypatch: pytest.MonkeyPatch) -> tuple[type[_CountingCatalogue], type[_CountingIndex]]:
    _CountingCatalogue.builds = 0
    _CountingCatalogue.given = []
    _CountingIndex.builds = 0
    _CountingIndex.args = []
    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", _CountingCatalogue)
    monkeypatch.setattr(tool_registry, "ToolIndex", _CountingIndex)
    return _CountingCatalogue, _CountingIndex


def test_an_index_is_built_again_only_after_the_catalogue_changes(counting) -> None:
    catalogue, index = counting
    registry = _registry("Alpha", "Bravo")
    registry.search("alpha", top_k=1)
    registry.search("bravo", top_k=1)
    registry.compute_effective_surface("t", ToolVisibilityPolicy(), query="alpha", top_k=1)
    assert (catalogue.builds, index.builds) == (1, 1)

    registry.register(_tool("Charlie", "charlie tool"))
    assert [tool.name for tool in registry.search("charlie", top_k=1)] == ["Charlie"]
    assert (catalogue.builds, index.builds) == (2, 2)

    registry.unregister("Charlie")
    registry.unregister("Charlie")
    assert registry.search("charlie", top_k=1) == []
    assert (catalogue.builds, index.builds) == (3, 3)


def test_the_replacements_get_the_documents_and_the_settings_the_search_used(counting) -> None:
    catalogue, index = counting
    registry = _registry("Alpha", "Bravo")
    tuned = dataclasses.replace(registry._default_settings, bm25_b=0.75)
    registry.search("alpha", top_k=1, retrieval=tuned)
    assert [[document.name for document in documents] for documents in catalogue.given] == [["Alpha", "Bravo"]]
    (built_catalogue, settings, lexicon), = index.args
    assert isinstance(built_catalogue, AnalyzedCatalogue)
    assert built_catalogue.names == ("Alpha", "Bravo")
    assert settings is tuned
    assert lexicon is Lexicon.bundled()


def test_a_search_without_settings_hands_the_replacement_the_default_ones(counting) -> None:
    _, index = counting
    registry = _registry("Alpha")
    registry.search("alpha", top_k=1)
    (_, settings, _), = index.args
    assert settings == registry._default_settings


def test_a_registry_without_a_lexicon_hands_the_replacement_none(counting) -> None:
    _, index = counting
    _registry("Alpha", lexicon=None).search("alpha", top_k=1)
    assert [lexicon for _, _, lexicon in index.args] == [None]


def test_a_given_lexicon_reaches_the_replacement(counting) -> None:
    _, index = counting
    own = Lexicon({"файл": ("file",)})
    _registry("Alpha", lexicon=own).search("alpha", top_k=1)
    assert [lexicon for _, _, lexicon in index.args] == [own]


def test_other_settings_reuse_the_analysis(counting) -> None:
    catalogue, index = counting
    registry = _registry("Alpha")
    registry.search("alpha", top_k=1)
    tuned = dataclasses.replace(registry._default_settings, bm25_b=0.75)
    registry.search("alpha", top_k=1, retrieval=tuned)
    registry.search("alpha", top_k=1, retrieval=tuned)
    assert (catalogue.builds, index.builds) == (1, 2)


def test_the_index_cache_is_bounded(counting) -> None:
    _, index = counting
    registry = _registry("Alpha")
    base = registry._default_settings
    variants = [dataclasses.replace(base, bm25_k1=1.0 + step / 10) for step in range(10)]
    for settings in variants:
        registry.search("alpha", top_k=1, retrieval=settings)
    assert len(registry._indexes) <= tool_registry._MAX_CACHED_INDEXES
    registry.search("alpha", top_k=1, retrieval=variants[0])
    assert index.builds == len(variants) + 1


def test_the_index_for_a_generation_is_built_through_the_replacement(counting) -> None:
    catalogue, index = counting
    registry = _registry("Alpha")
    generation, tools = registry._snapshot()
    built = registry._index_for(generation, tools, registry._default_settings)
    assert built.names == ("Alpha",)
    assert (catalogue.builds, index.builds) == (1, 1)


def test_an_error_from_a_replacement_comes_out_and_caches_nothing(monkeypatch: pytest.MonkeyPatch) -> None:
    class Broken(AnalyzedCatalogue):
        def __init__(self, documents: Iterable[object]) -> None:
            raise RuntimeError("no catalogue today")

    registry = _registry("Alpha")
    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", Broken)
    with pytest.raises(RuntimeError, match="no catalogue today"):
        registry.search("alpha", top_k=1)
    assert registry._catalogue is None
    monkeypatch.undo()
    assert [tool.name for tool in registry.search("alpha", top_k=1)] == ["Alpha"]


def test_a_replacement_that_builds_something_else_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(tool_registry, "ToolIndex", lambda catalogue, settings, lexicon: object())
    with pytest.raises(TypeError, match="not a ToolIndex"):
        _registry("Alpha").search("alpha", top_k=1)


def test_nothing_is_read_off_the_module_while_the_cache_serves(monkeypatch: pytest.MonkeyPatch) -> None:
    registry = _registry("Alpha")
    registry.search("alpha", top_k=1)
    monkeypatch.setattr(tool_registry, "ToolIndex", lambda *args: pytest.fail("the cached index was rebuilt"))
    assert [tool.name for tool in registry.search("alpha", top_k=1)] == ["Alpha"]


def test_a_subclass_without_an_init_is_built_as_before(monkeypatch: pytest.MonkeyPatch) -> None:
    class Plain(AnalyzedCatalogue):
        pass

    monkeypatch.setattr(tool_registry, "AnalyzedCatalogue", Plain)
    assert [tool.name for tool in _registry("Alpha", "Bravo").search("bravo", top_k=1)] == ["Bravo"]


# --- the bundled lexicon ----------------------------------------------------


@pytest.fixture
def lexicon_builds(monkeypatch: pytest.MonkeyPatch):
    builds: list[object] = []
    original = Lexicon.from_translations.__func__

    def counting(cls: type[Lexicon], translations: object) -> Lexicon:
        builds.append(translations)
        return original(cls, translations)

    tool_retrieval._bundled_lexicon.cache_clear()
    monkeypatch.setattr(Lexicon, "from_translations", classmethod(counting))
    yield builds
    monkeypatch.undo()
    tool_retrieval._bundled_lexicon.cache_clear()


def test_the_bundled_lexicon_is_built_once_for_every_registry(lexicon_builds) -> None:
    for _ in range(3):
        registry = tool_registry.ToolRegistry(
            [_tool("LexiconEdit", "Replace an exact string in an existing file."),
             _tool("LexiconRead", "Read a text file from the workspace.")]
        )
        assert [tool.name for tool in registry.search("отредактируй файл", top_k=1)] == ["LexiconEdit"]
    assert Lexicon.bundled() is Lexicon.bundled()
    assert len(lexicon_builds) == 1


def test_the_lexicon_is_built_from_the_bundled_translations(lexicon_builds) -> None:
    built = Lexicon.bundled()
    (translations,) = lexicon_builds
    assert "edit" in translations
    assert all(isinstance(phrases, list) for phrases in translations.values())
    assert built.expand("файл") == Lexicon.from_translations(translations).expand("файл")


def test_a_registry_without_the_lexicon_never_builds_it(lexicon_builds) -> None:
    _registry("Alpha", lexicon=None).search("alpha", top_k=1)
    assert lexicon_builds == []


def test_clearing_the_cache_builds_the_lexicon_again(lexicon_builds) -> None:
    first = Lexicon.bundled()
    tool_retrieval._bundled_lexicon.cache_clear()
    assert Lexicon.bundled() is not first
    assert len(lexicon_builds) == 2


def test_a_lexicon_replacement_that_builds_something_else_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    tool_retrieval._bundled_lexicon.cache_clear()
    monkeypatch.setattr(Lexicon, "from_translations", classmethod(lambda cls, translations: object()))
    try:
        with pytest.raises(TypeError, match="not a Lexicon"):
            Lexicon.bundled()
    finally:
        monkeypatch.undo()
        tool_retrieval._bundled_lexicon.cache_clear()


def test_the_untouched_classmethod_is_a_classmethod_with_a_func() -> None:
    assert isinstance(Lexicon.__dict__["from_translations"], classmethod)
    built = Lexicon.from_translations.__func__(Lexicon, {"edit": ["редактировать"]})
    assert isinstance(built, Lexicon)
    assert Lexicon.from_translations({"edit": ["редактировать"]}).expand("редактирова") == built.expand("редактирова")


def test_a_lexicon_subclass_can_call_its_super_init() -> None:
    class Wrapped(Lexicon):
        def __init__(self, expansions: dict[str, tuple[str, ...]]) -> None:
            self.seen = dict(expansions)
            super().__init__(expansions)

    own = Wrapped({"файл": ("file",)})
    assert own.seen == {"файл": ("file",)}
    assert own.expand("файл") == ("file",)
