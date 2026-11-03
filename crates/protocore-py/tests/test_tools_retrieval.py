# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The bound retrieval, surface and registry against the pin's recorded answers.

``export/gate/golden/tool_retrieval.jsonl`` is what the pinned package
answered (``export/gate/golden_cases/tool_retrieval.py``); the crate replays
it in ``crates/protocore/tests/tools_golden_retrieval.rs``. This file asks the
same questions through ``import protocore``, so what is checked here is the
binding: how Python objects are read and how answers are handed back. The
objects are duck-typed (a document, a settings value, a tool, a definition
are anything with the attributes the reference reads), because the
contracts' own classes are built by another area.
"""
from __future__ import annotations

import json
import re
from collections import Counter
from pathlib import Path
from types import SimpleNamespace

import pytest

from protocore.runtime import stemmers, text_analysis, tool_registry, tool_retrieval, tool_surface
from protocore.runtime.tool_retrieval import AnalyzedCatalogue, Lexicon, ToolIndex

GOLDEN = Path(__file__).resolve().parents[3] / "export" / "gate" / "golden" / "tool_retrieval.jsonl"


@pytest.fixture(scope="module")
def cases() -> list[dict]:
    return [json.loads(line) for line in GOLDEN.read_text(encoding="utf-8").split("\n") if line]


def _of(cases: list[dict], kind: str) -> list[dict]:
    found = [case for case in cases if case["kind"] == kind]
    assert found, f"no {kind} cases"
    return found


def _document(value: dict) -> SimpleNamespace:
    return SimpleNamespace(**value)


def _settings(value: dict) -> SimpleNamespace:
    return SimpleNamespace(**{key: float(item) if isinstance(item, str) else item for key, item in value.items()})


def test_stems_and_analysis(cases: list[dict]) -> None:
    for case in _of(cases, "stem")[::7]:
        assert stemmers.stem(case["word"]) == case["stem"]
        assert stemmers.stem_english(case["word"]) == case["en"]
        assert stemmers.stem_russian(case["word"]) == case["ru"]
    for case in _of(cases, "text")[::3]:
        text = case["text"]
        assert text_analysis.fold(text) == case["fold"]
        assert text_analysis.raw_tokens(text) == case["raw"]
        assert text_analysis.content_words(text) == case["content"]
        assert text_analysis.analyze(text) == case["analyze"]
        assert tool_retrieval.split_summary(text) == tuple(case["summary"])
        properties = {text: {"description": text}, "x": {"description": ""}, "y": 1}
        assert tool_retrieval.parameter_text(properties) == case["params"]


def test_the_reference_patterns_are_compiled_as_the_pin_spells_them() -> None:
    assert isinstance(stemmers._RU_VERB, re.Pattern)
    assert stemmers._RU_ADJECTIVE.search("красивые").group(0) == "ые"
    assert text_analysis.STOPWORDS == text_analysis._STOPWORDS_EN | text_analysis._STOPWORDS_RU
    assert "пожалуйста" in text_analysis.STOPWORDS
    assert stemmers.MIN_STEM_LENGTH == 3
    assert stemmers._EN_STEP2[0] == ("ational", "ate")
    assert stemmers._is_consonant("toy", 2) is True
    assert stemmers._is_consonant("by", 1) is False
    with pytest.raises(IndexError):
        stemmers._is_consonant("yy", -1)


def test_tool_lines(cases: list[dict]) -> None:
    for case in _of(cases, "tool_line")[::5]:
        definition = case["definition"]
        duck = SimpleNamespace(
            name=definition["name"],
            description=definition["description"],
            parameters=SimpleNamespace(**definition["parameters"]),
        )
        assert tool_retrieval.tool_line(duck) == case["line"]


def test_the_bundled_lexicon(cases: list[dict]) -> None:
    lexicon = Lexicon.bundled()
    assert Lexicon.bundled() is lexicon
    whole = _of(cases, "lexicon")[0]
    assert len(lexicon) == whole["size"]
    assert {key: list(value) for key, value in lexicon._expansions.items()} == whole["expansions"]
    with pytest.raises(TypeError):
        lexicon._expansions["файл"] = ("changed",)  # type: ignore[index]
    for case in _of(cases, "expand")[::11]:
        assert lexicon.expand(case["term"]) == tuple(case["expansion"])
    custom = Lexicon.from_translations({"edit": ["редактировать"]})
    assert "edit" in custom.expand("отредактируй") or custom.expand("редактируй")


def test_rankings_through_the_binding(cases: list[dict]) -> None:
    catalogues = {case["name"]: AnalyzedCatalogue([_document(d) for d in case["documents"]])
                  for case in _of(cases, "catalogue")}
    for case in _of(cases, "catalogue"):
        catalogue = catalogues[case["name"]]
        assert list(catalogue.names) == case["names"]
        assert [d.name for d in catalogue.documents] == case["names"]
        assert [float(v) for v in case["average_lengths"]] == list(catalogue.average_lengths)
    indexes: dict[tuple[str, str], ToolIndex] = {}
    for case in _of(cases, "rank")[::4]:
        key = (case["catalogue"], case["variant"])
        if key not in indexes:
            indexes[key] = ToolIndex(
                catalogues[case["catalogue"]], _settings(case["settings"]), Lexicon.bundled() if case["lexicon"] else None
            )
        index = indexes[key]
        query = case["query"]
        assert [[t, repr(w)] for t, w in index.weighted_query(query).items()] == case["weighted"]
        assert [[p, repr(s)] for p, s in sorted(index.scores(query).items())] == case["scores"]
        assert index.rank(query, 10) == case["rank"]
        assert index.fallback(query, 5) == case["fallback"]


def test_the_fallback_matcher_is_built_on_first_use_and_kept() -> None:
    catalogue = AnalyzedCatalogue([_document({"name": "Remember", "description": "Save a fact to long-term memory.",
                                              "search_hint": "", "parameters": ""})])
    assert catalogue._fallback is None
    assert catalogue.fallback("памяти memo", 5) == ["Remember"]
    matcher = catalogue._fallback
    assert matcher is not None
    assert catalogue.fallback("memor", 5) == ["Remember"]
    assert catalogue._fallback is matcher
    assert matcher.match("memory", 5, None) == ["Remember"]


def test_the_document_cache_counts_like_lru_cache() -> None:
    documents = [_document({"name": f"Cache{index}", "description": f"Tool number {index}.", "search_hint": "",
                            "parameters": ""}) for index in range(3)]
    AnalyzedCatalogue(documents)
    before = tool_retrieval._analyze_document.cache_info()
    AnalyzedCatalogue(documents)
    after = tool_retrieval._analyze_document.cache_info()
    assert after.misses == before.misses
    assert after.hits - before.hits == 3
    assert isinstance(tool_retrieval._analyze_field("files files file"), Counter)


def _tool(document: dict, always_load: bool) -> SimpleNamespace:
    definition = SimpleNamespace(
        name=document["name"],
        description=document["description"],
        parameters=SimpleNamespace(properties={word: {} for word in document["parameters"].split()}, required=[]),
    )
    return SimpleNamespace(name=document["name"], definition=definition, search_hint=document["search_hint"],
                           always_load=always_load)


def test_the_registry_searches_and_clips_as_the_pin(cases: list[dict]) -> None:
    catalogue = _of(cases, "registry_catalogue")[0]
    always = set(catalogue["always_load"])
    registry = tool_registry.ToolRegistry([_tool(d, d["name"] in always) for d in catalogue["documents"]])
    policies = {name: SimpleNamespace(**{key: frozenset(value) for key, value in policy.items()})
                for name, policy in catalogue["policies"].items()}
    for case in _of(cases, "registry")[::3]:
        policy = policies[case["policy"]]
        found = registry.search(case["query"], top_k=case["top_k"], policy=policy)
        assert [tool.name for tool in found] == case["search"]
        surface = registry.compute_effective_surface("t", policy, query=case["query"], top_k=case["top_k"])
        assert [definition.name for definition in surface] == case["surface"]
    assert len(registry) == len(catalogue["documents"])
    assert "Read" in registry and 3 not in registry
    generation, tools = registry._snapshot()
    assert sorted(tools) == sorted(d["name"] for d in catalogue["documents"])
    assert len(registry._indexes) <= tool_registry._MAX_CACHED_INDEXES


def test_a_registry_without_a_lexicon_does_not_expand() -> None:
    tools = [_tool({"name": "Edit", "description": "Replace an exact string in an existing file.", "search_hint": "",
                    "parameters": ""}, False),
             _tool({"name": "Read", "description": "Read a text file.", "search_hint": "", "parameters": ""}, False)]
    assert [t.name for t in tool_registry.ToolRegistry(tools).search("отредактируй файл", top_k=1)] == ["Edit"]
    assert tool_registry.ToolRegistry(tools, lexicon=None).search("отредактируй", top_k=1) == []
    with pytest.raises(TypeError):
        tool_registry.ToolRegistry(tools, lexicons=None)


class _Dumped:
    def __init__(self, name: str, description: str, serialised: str) -> None:
        self.name, self.description, self._serialised = name, description, serialised

    def model_dump_json(self) -> str:
        return self._serialised


def test_surfaces_digest_as_the_pin(cases: list[dict]) -> None:
    tool_surface.forget_tool_surfaces()
    for case in _of(cases, "surface"):
        tools = [_Dumped(d["name"], d["description"], s) for d, s in zip(case["definitions"], case["serialised"],
                                                                          strict=True)]
        surface = tool_surface.read_tool_surface(tools)
        assert surface.digest == case["digest"]
        assert surface.names == tuple(d["name"] for d in case["definitions"])
        assert surface.definitions == tuple(case["serialised"])
    assert len(tool_surface._descriptions) <= 8
    first = tool_surface.read_tool_surface([_Dumped("read", "reads a file", "{}")])
    assert tool_surface.surface_descriptions(first.digest) == {"read": "reads a file"}
    assert tool_surface.surface_needs_describing(first.digest, "a")
    tool_surface.note_surface_described(first.digest, "a")
    assert not tool_surface.surface_needs_describing(first.digest, "a")
    assert (first.digest, "a") in tool_surface._described
    tool_surface._forget_claims_for(first.digest)
    assert tool_surface.surface_needs_describing(first.digest, "a")
    assert tool_surface._serialise(3) == "3"
    tool_surface.forget_tool_surfaces()
    assert tool_surface.surface_descriptions(first.digest) is None
