# Native port: area `tools`

Tool registry, retrieval, surface, deferral and the built-in tools.

Written by this area only (`export/owners.d/tools.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Built and answering the pin:

- **Stemmers** (`crates/protocore/src/runtime/stemmers.rs`): Snowball Russian over the
  RV region and Porter (1980), with the reference's end-anchored, leftmost-match
  suffix semantics (including `(?<=[ая])` alternatives and the `$`-before-newline
  case of `_RU_RV`) written as suffix scans on characters.
- **Text analysis** (`runtime/text_analysis.rs`): identifier splitting, folding,
  stopwords, stems. Python's `str` and `re` classes (`casefold`, `isalpha`,
  `islower`, `istitle`, `isupper`, `split`, `strip`, `\w`, `\d`, `\s`) are read
  from tables of the reference interpreter's Unicode database
  (`runtime/text_analysis/tables.rs`, written by `export/scripts/gen_text_tables.py`,
  checked by `gate.d/tools.toml` `text_tables`), not from Rust's own Unicode.
- **Retrieval** (`runtime/tool_retrieval.rs`): `Lexicon` (bundled one built once per
  process, imperatives, verb-prefix lookup), `split_summary`, `tool_line`,
  `parameter_text`, the per-document analysis cache (LRU, 8192), `AnalyzedCatalogue`,
  `ToolIndex` (BM25F, the 25-term cap ranked by effective idf), the fallback matcher,
  and the stem cache (`cached_stem` / `cached_stems`: an LRU of 65 536 words that
  counts hits and misses and evicts as the pin's `functools.lru_cache` on `stem`
  does; a field or a query takes its lock once for all its words).
  Floats are summed in the reference's order, so scores equal the pin's to the bit.
- **Registry** (`runtime/tool_registry.rs`): `RegistryCore<T>` is the whole logic over
  any tool handle — generations, groups, the index cache (4 per generation, newer
  generation wins), `search`, the three-layer `compute_effective_surface`, host
  ranker fusion. What it needs to know about a tool (document, `always_load`) it asks
  through a closure outside every lock. `ToolRegistry` implements the registry port
  over `Arc<dyn Tool>`; it reads `search_hint` / `always_load` off the port's `Tool`
  when it makes a document or a surface, as the reference reads them off the tool.
- **Surface** (`runtime/tool_surface.rs`): `read_tool_surface` /
  `read_tool_surface_parts`, `definition_json` (= `model_dump_json()` of the pin's
  `ToolDefinition`), digest, `tool_surface_tokens(_with)`, per-audience claims,
  descriptions by digest, `forget_claims_for`, `cache_keys`. Public API is additive
  only from here on: the context area builds on it.
- **Binding** (`crates/protocore-py/src/bind/tools/`): all names of
  `runtime.{stemmers,text_analysis,tool_retrieval,tool_surface,tool_registry}`.
  Objects are read by attribute (documents, settings, policies, definitions, tools),
  so the binding works with the contracts' Python classes once the types area builds
  them. `ToolSurface` is made with `dataclasses.make_dataclass`. `_analyze_document`,
  `_stem`, `_bundled_lexicon` are callables with `cache_info()` / `cache_clear()`.

Checks: `crates/protocore/tests/tools_golden_retrieval.rs` replays
`export/gate/golden/tool_retrieval.jsonl` (recorded on the pin by
`export/gate/golden_cases/tool_retrieval.py`: ~10k stems, ~1.5k texts, tool lines,
the lexicon and 4k expansions, 4k rank cases over six catalogues and three settings,
30 surfaces, 600 registry search/clip cases); `tools_caches.rs` holds the native
substitutes of the five monkeypatch nodes (`native_exceptions.d/tools.toml`);
`crates/protocore-py/tests/test_tools_retrieval.py` asks the golden questions
through `import protocore`.

Timing (`tools_bench_retrieval.rs`, release, against the pin on the same machine):
see the area's report; the analysis of a new catalogue is 4–6× faster, an index
build 6–16×, a query 1.2–5×.

## Where it stops

- `runtime.tool_deferral`, `tools.ask_user`, `tools.memory`, `tools.tool_search`
  (110 names) are stand-ins. `ask_user`/`memory`/`tool_search` declare Pydantic
  models (the model base is the types area's) and subclass `Tool`; the deferral
  functions take the engine (`EngineView`).
- A tool is filed and sorted under the name it had when registered; the reference
  reads `tool.name` again on every sort.
- The native classes cannot be patched through the module (the five native
  exceptions); a Python subclass of `AnalyzedCatalogue` / `ToolIndex` that does its
  work in `__init__` is not supported; `ToolRegistry._catalogue` is a fresh tuple per
  read (the reference returns the stored one).

## Files

Every file this area owns matches a pattern of `export/owners.d/tools.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/tools.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/tools.toml`, `export/gate/log_messages.d/tools.toml`,
`export/gate/gate.d/tools.toml` (its checks) and `export/facade/native.d/tools.toml` (the
names the extension builds for its modules).
