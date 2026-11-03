#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Golden cases of tool retrieval, the tool surface and the registry, read off the pin.

Run with the interpreter of the pinned upstream package, the pinned checkout on
``sys.path``; it writes ``export/gate/golden/tool_retrieval.jsonl``, which
``crates/protocore/tests/tools_golden_retrieval.rs`` replays on the crate:

    <pinned python> export/gate/golden_cases/tool_retrieval.py --out FILE
    python3 export/gate/golden_cases/tool_retrieval.py --check   # the gate

The texts are the pin's own: every string constant of the upstream tests that
answer for retrieval and the registry, the descriptions of the pin's built-in
tools, the bundled lexicon's words, and synthetic texts that reach the corners
of Python's ``str`` (case folding, title case, digits that are not decimal,
whitespace that ``str.split`` cuts and Rust's does not). One JSON object per
line, by ``kind``:

- ``stem``: ``stem``, ``stem_english`` and ``stem_russian`` of one word;
- ``text``: ``fold``, ``split_identifier``, ``raw_tokens``, ``content_words``,
  ``analyze`` and ``split_summary`` of one text;
- ``tool_line``: a definition (``model_dump(mode="json")``) and its line;
- ``lexicon``: the bundled lexicon's expansions, whole; ``expand``: what a
  term expands to (verb-prefix lookups included);
- ``catalogue``: a named catalogue of documents, with its average and per
  document field lengths; ``rank``: one query against one catalogue under one
  settings value - the weighted query, every score, the ranking at ten, and
  the fallback at five;
- ``surface``: definitions, their serialisation, the digest and the token
  weight under the default constants;
- ``registry``: a registry over a catalogue, ``search`` and
  ``compute_effective_surface`` under policies and clips.

Floats are written as ``repr``, which reads back to the same double.
"""
from __future__ import annotations

import sys

if __name__ == "__main__" and sys.argv[1:] == ["--check"]:
    sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parents[2] / "scripts"))
    from _gate_golden import check

    raise SystemExit(check("export/gate/golden_cases/tool_retrieval.py", "tool_retrieval.jsonl",
                           ["--out", "{out}"], to_file=True))

import argparse
import ast
import dataclasses
import importlib
import json
from pathlib import Path

from protocore.contracts.runtime_constants import LoopConstants
from protocore.contracts.tool_registry import ToolVisibilityPolicy
from protocore.contracts.tool_retrieval import RetrievalSettings, ToolDocument
from protocore.contracts.types import ToolDefinition, ToolParameterSchema
from protocore.runtime import stemmers, text_analysis, tool_retrieval, tool_surface
from protocore.runtime.tool_retrieval import AnalyzedCatalogue, Lexicon, ToolIndex

PIN = Path(tool_retrieval.__file__).resolve().parents[2]
OUT = Path(__file__).resolve().parents[1] / "golden" / "tool_retrieval.jsonl"

TEST_FILES = (
    "tests/unit/runtime/test_tool_retrieval.py",
    "tests/unit/runtime/test_tool_retrieval_bare_name.py",
    "tests/unit/runtime/test_tool_retrieval_caching.py",
    "tests/unit/runtime/test_tool_retrieval_devops_ru.py",
    "tests/unit/runtime/test_tool_retrieval_imperatives_ru.py",
    "tests/unit/runtime/test_tool_retrieval_long_query.py",
    "tests/unit/runtime/test_tool_retrieval_quality.py",
    "tests/unit/runtime/test_tool_registry.py",
    "tests/unit/runtime/test_tool_registry_clip_zero.py",
    "tests/unit/runtime/test_tool_surface.py",
    "tests/unit/runtime/test_tool_surface_forced_pins.py",
    "tests/unit/tools/test_ask_user_search_hint.py",
    "tests/unit/tools/test_memory_tools.py",
    "tests/scenarios/test_tool_deferral.py",
)
SOURCE_FILES = (
    "protocore/tools/ask_user.py",
    "protocore/tools/memory.py",
    "protocore/tools/tool_search.py",
    "protocore/runtime/tool_deferral.py",
)
CATALOGUE_MODULES = {
    "quality": "tests.unit.runtime.test_tool_retrieval_quality",
    "devops": "tests.unit.runtime.test_tool_retrieval_devops_ru",
    "imperatives": "tests.unit.runtime.test_tool_retrieval_imperatives_ru",
    "long_query": "tests.unit.runtime.test_tool_retrieval_long_query",
    "bare_name": "tests.unit.runtime.test_tool_retrieval_bare_name",
}

SYNTHETIC = [
    "", " ", "a", "id", "ui", "db", "utf8", "e5small", "e5-small", "HTTPServer", "BrowserOpen",
    "browserOpen", "mcp__github__get_issue", "module.Class.method", "path/to/file.py",
    "Mcp_Github_list_pull_requests", "__init__", "--flag", "a.b.c.", "...", "x-1-y", "v2.0.1",
    "Straße STRASSE ß ẞ", "ǅungla ǈ ǋ Ǳ", "İstanbul ı I", "ΣΊΣΥΦΟΣ ὈΔΥΣΣΕΎΣ ς", "ﬁle ﬂow ﬀ",
    "ǰ ẖ ẘ ŉ", "x² ³ ½ ① Ⅻ", "٣٤ ४२ ໒", "a\u00a0b\u2003c\u3000d\u2028e\u2029f", "a\x1cb\x1dc\x1ed\x1ff",
    "tab\there\nnewline\rcr\x0bvt\x0cff", "ёлка ЁЛКА Ёлка", "ПриветМир приветМир ПРИВЕТмир",
    "HTTPСервер", "файлы файлов файлам", "СохранитьФайл", "save_файл", "Ünïcödé ñ é",
    "日本語のテキスト", "한국어 텍스트", "emoji 🚀 rocket", "שלום עולם", "مرحبا بالعالم",
    "क्षत्रिय हिन्दी", "Ǆ ǅ ǆ", "ﬃ ﬄ ﬅ", "ᾈ ᾉ ᾼ", "Ⓐ ⓑ", "𝐀𝐁𝐂 𝒶𝒷", "ꭰꭱ ᏸ", "Ԙ ԙ",
    "пере", "переведи", "отредактируй", "скопируй", "найди", "найти", "сделай", "закоммить",
    "интересоваться", "развивавшись", "красивейший", "длинный", "радость", "гость", "выпивши",
    "читавши", "читающий", "абвгд", "бвгд", "слово\n", "сл\nово", "ов", "ость", "дело",
    "caresses", "ponies", "ties", "caress", "cats", "feed", "agreed", "plastered", "bled",
    "motoring", "sing", "conflated", "troubled", "sized", "hopping", "tanned", "falling",
    "hissing", "fizzed", "failing", "filing", "happy", "sky", "relational", "conditional",
    "rational", "valenci", "hesitanci", "digitizer", "conformabli", "radicalli", "differentli",
    "vileli", "analogousli", "vietnamization", "predication", "operator", "feudalism",
    "decisiveness", "hopefulness", "callousness", "formaliti", "sensitiviti", "sensibiliti",
    "triplicate", "formative", "formalize", "electriciti", "electrical", "hopeful", "goodness",
    "revival", "allowance", "inference", "airliner", "gyroscopic", "adjustable", "defensible",
    "irritant", "replacement", "adjustment", "dependent", "adoption", "homologou", "communism",
    "activate", "angulariti", "homologous", "effective", "bowdlerize", "probate", "rate",
    "cease", "controll", "roll", "yyy", "yes", "ies", "sss", "eed", "ing", "ed",
    "Transition an issue to a new status (e.g. done). Then more.",
    "Search files, etc. Use it when you need. Then.", "Search files, etc. and more.",
    "Open (a bracket. That never closes", "One [two. three] four. Five.", "Ends with e.g. Next one.",
    "Т.е. это пример. Дальше т.д. и т.п. Конец.", "Done!  Next?\tLast.", "No terminal punctuation",
    "Unicode end.\u3000Next", "Dots... Next.", "A..b. C", "Version 2.0. Next.",
    "Read a file.\n\nWith a blank line.", "approx. 5 minutes. Then", "See cf. above.  Right",
]


def _r(value: float) -> str:
    return repr(float(value))


def _constants(paths: tuple[str, ...]) -> list[str]:
    found: list[str] = []
    for relative in paths:
        tree = ast.parse((PIN / relative).read_text(encoding="utf-8"))
        for node in ast.walk(tree):
            if isinstance(node, ast.Constant) and isinstance(node.value, str) and len(node.value) <= 1500:
                found.append(node.value)
    return found


def _unique(items) -> list:
    seen: dict = {}
    for item in items:
        seen.setdefault(item, None)
    return list(seen)


def _document(document: ToolDocument) -> dict:
    return dataclasses.asdict(document)


def _settings(settings: RetrievalSettings) -> dict:
    return {field.name: (_r(getattr(settings, field.name)) if isinstance(getattr(settings, field.name), float)
                         else getattr(settings, field.name)) for field in dataclasses.fields(settings)}


def _catalogues() -> dict[str, tuple[ToolDocument, ...]]:
    catalogues = {name: tuple(importlib.import_module(module)._CATALOGUE) for name, module in CATALOGUE_MODULES.items()}
    merged: dict[str, ToolDocument] = {}
    for documents in catalogues.values():
        for document in documents:
            merged.setdefault(document.name, document)
    catalogues["merged"] = tuple(merged.values())
    return catalogues


def _queries(texts: list[str]) -> list[str]:
    short = [text for text in texts if 0 < len(text) <= 160]
    queries = short[::5]
    modules = [importlib.import_module(module) for module in CATALOGUE_MODULES.values()]
    for module in modules:
        for name in ("_ENGLISH", "_RUSSIAN", "_QUERIES"):
            for query, _ in getattr(module, name, ()):
                queries.append(query)
        context = getattr(module, "_CONTEXT", None)
        if isinstance(context, str):
            queries.append(context)
            queries.append(context + " найди файл")
    return _unique(queries)


def _definition(name: str, description: str, properties: dict, required: list[str]) -> ToolDefinition:
    return ToolDefinition(
        name=name,
        description=description,
        parameters=ToolParameterSchema(properties=properties, required=required),
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=OUT)
    args = parser.parse_args()
    lines: list[dict] = []

    texts = _unique([*SYNTHETIC, *_constants(TEST_FILES), *_constants(SOURCE_FILES)])
    translations = json.loads((PIN / "protocore/runtime/tool_retrieval_lexicon.json").read_text(encoding="utf-8"))

    words = list(SYNTHETIC)
    for text in texts:
        words.extend(text_analysis.raw_tokens(text))
        words.extend(text.split())
    for english, russian in translations.items():
        words.extend(text_analysis.raw_tokens(english))
        for phrase in russian:
            words.extend(text_analysis.raw_tokens(phrase))
            words.extend(form for word in text_analysis.raw_tokens(phrase) for form in tool_retrieval._imperatives(word))
    for word in _unique(words):
        lines.append({
            "kind": "stem",
            "word": word,
            "stem": stemmers.stem(word),
            "en": stemmers.stem_english(word),
            "ru": stemmers.stem_russian(word),
        })

    for text in texts:
        lines.append({
            "kind": "text",
            "text": text,
            "fold": text_analysis.fold(text),
            "split": text_analysis.split_identifier(text),
            "raw": text_analysis.raw_tokens(text),
            "content": text_analysis.content_words(text),
            "analyze": text_analysis.analyze(text),
            "summary": list(tool_retrieval.split_summary(text)),
            "params": tool_retrieval.parameter_text({text: {"description": text}, "x": {"description": ""}, "y": 1}),
        })

    for index, text in enumerate(texts[:400]):
        definition = _definition(
            f"Tool{index}", text, {"path": {"type": "string"}, "mode": {"description": text}}, ["mode"] if index % 2 else []
        )
        lines.append({"kind": "tool_line", "definition": definition.model_dump(mode="json"),
                      "line": tool_retrieval.tool_line(definition)})

    lexicon = Lexicon.bundled()
    expansions = {source: list(targets) for source, targets in sorted(lexicon._expansions.items())}
    lines.append({"kind": "lexicon", "size": len(lexicon), "expansions": expansions})
    terms = _unique(
        stemmers.stem(word)
        for text in texts
        for word in text_analysis.content_words(text)
    )
    terms.extend(prefix + source for prefix in ("пере", "по", "с", "от", "раз", "вы") for source in list(expansions)[:300])
    for term in _unique(terms):
        expansion = lexicon.expand(term)
        lines.append({"kind": "expand", "term": term, "expansion": list(expansion)})

    defaults = RetrievalSettings.from_constants(LoopConstants())
    variants = {
        "defaults": (defaults, True),
        "no_lexicon": (dataclasses.replace(defaults, lexicon_weight=0.0, search_hint_weight=2.0), False),
        "tuned": (dataclasses.replace(defaults, bm25_b=0.75, bm25_k1=1.2, parameters_weight=0.0,
                                      lexicon_weight=0.8), True),
    }
    queries = _queries(texts)
    for name, documents in _catalogues().items():
        catalogue = AnalyzedCatalogue(documents)
        lines.append({
            "kind": "catalogue",
            "name": name,
            "documents": [_document(document) for document in documents],
            "names": list(catalogue.names),
            "field_lengths": [list(lengths) for lengths in catalogue.field_lengths],
            "average_lengths": [_r(value) for value in catalogue.average_lengths],
        })
        for variant, (settings, with_lexicon) in variants.items():
            index = ToolIndex(catalogue, settings, lexicon if with_lexicon else None)
            if variant != "defaults" and name != "merged":
                continue
            for query in queries:
                scores = index.scores(query)
                lines.append({
                    "kind": "rank",
                    "catalogue": name,
                    "variant": variant,
                    "settings": _settings(settings),
                    "lexicon": with_lexicon,
                    "query": query,
                    "weighted": [[term, _r(weight)] for term, weight in index.weighted_query(query).items()],
                    "scores": [[position, _r(score)] for position, score in sorted(scores.items())],
                    "rank": index.rank(query, 10),
                    "fallback": index.fallback(query, 5),
                })

    tool_surface.forget_tool_surfaces()
    rc = LoopConstants()
    groups = [texts[start:start + 7] for start in range(0, min(len(texts), 210), 7)]
    for number, group in enumerate(groups):
        definitions = [
            _definition(f"T{number}_{index}", text, {"a": {"type": "string", "description": text, "n": 1.5e20 * index,
                                                         "m": 1e-7 * index, "k": index}}, ["a"] if index % 2 else [])
            for index, text in enumerate(group)
        ]
        surface = tool_surface.read_tool_surface(definitions)
        lines.append({
            "kind": "surface",
            "definitions": [definition.model_dump(mode="json") for definition in definitions],
            "serialised": list(surface.definitions),
            "digest": surface.digest,
            "tokens": tool_surface.tool_surface_tokens(surface, rc),
        })

    from protocore.runtime.tool_registry import ToolRegistry  # noqa: PLC0415
    from tests.unit.runtime._tool_fixtures import MockTool  # noqa: PLC0415

    policies = {
        "open": ToolVisibilityPolicy(),
        "visible": ToolVisibilityPolicy(visible=frozenset({"Read", "Write", "Edit", "Bash", "WebSearch"}),
                                        pinned=frozenset({"Remember"}), forced_pinned=frozenset({"Grep"}),
                                        blocked=frozenset({"Write"})),
        "pinned": ToolVisibilityPolicy(pinned=frozenset({"Read", "AskUser"}), forced_pinned=frozenset({"Bash"})),
    }
    documents = _catalogues()["quality"]
    registry = ToolRegistry(
        [MockTool(tool_name=document.name, description=document.description, search_hint=document.search_hint)
         for document in documents]
    )
    from protocore.runtime.tool_registry import tool_document  # noqa: PLC0415

    lines.append({
        "kind": "registry_catalogue",
        "catalogue": "quality",
        "documents": [_document(tool_document(tool)) for tool in registry.list_all()],
        "always_load": [tool.name for tool in registry.list_all() if getattr(tool, "always_load", False)],
        "policies": {name: {"visible": sorted(policy.visible), "blocked": sorted(policy.blocked),
                            "pinned": sorted(policy.pinned), "forced_pinned": sorted(policy.forced_pinned)}
                     for name, policy in policies.items()},
    })
    for query in queries[:100]:
        for policy_name, policy in policies.items():
            for top_k in (0, 2, 12):
                lines.append({
                    "kind": "registry",
                    "catalogue": "quality",
                    "query": query,
                    "policy": policy_name,
                    "top_k": top_k,
                    "search": [tool.name for tool in registry.search(query, top_k=top_k, policy=policy)],
                    "surface": [d.name for d in registry.compute_effective_surface("t", policy, query=query,
                                                                                    top_k=top_k)],
                })

    with args.out.open("w", encoding="utf-8") as out:
        for line in lines:
            out.write(json.dumps(line, ensure_ascii=False, sort_keys=False) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
