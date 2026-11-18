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
- **Deferral** (`runtime/tool_deferral.rs`): `plan_tool_deferral` (the choice of
  groups: restored floor, lazy, dynamic, token budget, count limit with the room for
  loaded tools, eager groups yielding only to the count), `render_tool_catalogue`,
  `tool_rules_scope` / `tool_rules_mark` (HMAC-SHA256 under the host's key or a
  per-process random one), `group_load_overflow`, `held_call_text`, `group_states`,
  and `DeferralSlots`, the module's private engine attributes as one slot type. Bound
  in `bind/tools/deferral.rs`; `ToolDeferral` is a native frozen dataclass.
- **Built-in tools** (`tools/{ask_user,memory,tool_search}.rs`): the input models on
  the model base (`frozen_py_model!`) with the reference's bounds and validators as
  check and load functions (`AskUser*`; `kind` coalesced; a lax-int `limit`; a
  comma-separated `select`), `_inline_json_schema`, the constants and the helpers that
  take no `ToolContext`. `AskUserTool` is a `Tool` subclass made with native methods on
  first access (`bind/tools/native_class.rs`); `invoke` is a native coroutine that
  validates and raises the facade's `AskUserPauseRequested`.

Checks: `crates/protocore/tests/tools_golden_deferral.rs` replays
`export/gate/golden/tool_deferral.jsonl` (`export/gate/golden_cases/tool_deferral.py`,
`gate.d` check `golden_tool_deferral`: 672 plans over four catalogues, three group sets,
eight constant sets and seven argument sets, with the group states; 128 overflows; 10
catalogues rendered directly; 96 held-call answers; 15 marks; 3 discovery sets), and
`crates/protocore-py/tests/test_tools_deferral.py` the same through the facade;
`test_tools_builtin.py` compares the built-in models' verdicts, dumps and schemas with
the pin's. `crates/protocore/tests/tools_golden_retrieval.rs` replays
`export/gate/golden/tool_retrieval.jsonl` (recorded on the pin by
`export/gate/golden_cases/tool_retrieval.py`: ~10k stems, ~1.5k texts, tool lines,
the lexicon and 4k expansions, 4k rank cases over six catalogues and three settings,
30 surfaces, 600 registry search/clip cases); `tools_caches.rs` holds the native
substitute of the surface's costing property and
the registry's cache properties on the crate's counters and builders;
`test_tools_registry_builders.py` holds the same through the module's names;
`crates/protocore-py/tests/test_tools_retrieval.py` asks the golden questions
through `import protocore`.

Timing (`tools_bench_retrieval.rs`, release, against the pin on the same machine):
see the area's report; the analysis of a new catalogue is 4–6× faster, an index
build 6–16×, a query 1.2–5×.

## Where it stops

- Built over an engine, in the crate (`runtime/tool_deferral.rs`, `SurfaceEngine`,
  implemented for `QueryEngine`): `build_tool_surface`, `ensure_tool_deferral`,
  `seed_tool_groups`, `seed_group_events`, `observe_dispatched_tool`,
  `calls_held_for_rules`, `hold_call_for_rules`, `tool_group_states`, `catalogue_key`,
  `unpinned_policy`, `catalogue_follows_load`, `tool_catalogue_block`,
  `tools_loaded_this_step`, `group_of`, `admits`. The state the
  reference keeps on the engine is `DeferralState` (the eight attributes `rearm`
  preserves) and `DeferralSlots` (the two it drops). Until the engine's state holds
  all of `DeferralState`, `_tool_deferral`, `_restored_deferred_groups` and
  `_tool_rules_mark` are the engine state's and the other five are in a slot.
  `crates/protocore/tests/tools_surface_engine.rs` asks it.
- Bound over the engine object (`bind/tools/deferral_engine.rs`): the 22 functions of
  `runtime/tool_deferral.py` that take the engine, run over the crate's engine under a
  `QueryEngineCore` (`engine::view::native_engine`) with a call context of their own,
  detached from any drive; any other object is a `TypeError`. The ten private
  attributes the module keeps are engine slots (`engine::slot_attrs`): the eight the
  re-arm keeps read the engine state's `deferral`, the two it drops are
  `DeferralSlots`. `_tool_deferral_key` reads as an empty tuple when set and accepts
  only `None` (the key is made by the engine and compared in the crate).
  `crates/protocore-py/tests/test_tools_deferral_engine.py` asks it.
- `Tool` gained three methods with defaults (`always_loaded`, `tool_group`,
  `discovers_tools`; a ports-area change) so a host's tool answers `getattr(tool,
  "tool_group")`, its own `tool_roles` and `always_load`.
- `RememberTool`, `RecallTool`, `ForgetTool`, `build_memory_tools` and
  `ToolSearchTool` are native classes with native methods (`bind/tools/memory_tools.rs`,
  `tool_search_tool.rs`; `invoke` is a coroutine of steps, `script.rs`).
- `RememberInput`, `RecallInput` and `ForgetInput` are the native classes in the facade.
  A host's subclass with fields of its own (a tag a write policy reads, a filter a
  store applies) is a Pydantic-like subclass of the native class (the model base's
  `model/subclass.py`); `crates/protocore-py/tests/test_tools_memory_inputs.py` asks
  such subclasses, and the classes themselves, the pin's questions. The pin's
  `tests/unit/tools/test_memory_tool_seams.py` collects on the wheel: its contract test
  passes with the other 14.
- A tool is filed and sorted under the name it had when registered; the reference
  reads `tool.name` again on every sort.
- The registry builds its catalogue and its indexes through the names
  `AnalyzedCatalogue` and `ToolIndex` of `protocore.runtime.tool_registry`, as the
  reference does: when the cache misses it reads both off the module and, if one is
  no longer the native class (a counting subclass a test or a host put there), builds
  through that class and keeps what it returns. The crate's `Builders` is the seam
  (`index_for_with`, `rank_with`, `search_with`, `compute_effective_surface_with`);
  without one the build is the crate's own. The documents are handed over in the
  order the tools were registered, as the reference's dict holds them, and a subclass counts or
  wraps a construction: its `__init__` runs after the native `__new__` made the state.
  What the native object cannot honour is refused with `UnbuiltError`, never ignored:
  a subclass of `AnalyzedCatalogue`, `ToolIndex` or `Lexicon` that passes up to
  `super().__init__(...)` other arguments than it was made from (documents filtered,
  other settings or expansions), and a replacement class the registry builds through
  that carries its own version of a member of the native class (`rank`, `fallback`,
  `documents`, `scores`, ... - on the class or the instance), which the registry,
  ranking with the crate's code, would never call.
- `tool_surface_tokens` reads `estimate_tokens` off `protocore.runtime.tool_surface` when
  a digest has to be costed (the cache missed) and, if the name is no longer the native
  `token_counting.estimate_tokens`, calls what it finds with `(text, constants)` for
  every definition, as the reference's module does; a cached digest reads nothing.
  The crate's `tool_surface_tokens_with` is the seam.
- `Lexicon.from_translations` is a real `classmethod` on the native class (it has a
  `__func__`, and a host can wrap it). The shared bundled lexicon (`Lexicon.bundled()`,
  `_bundled_lexicon()`, and what every registry takes) is built when missing: by the
  crate while `from_translations` is the one installed at import, otherwise as the
  reference does, `Lexicon.from_translations(<the bundled translations>)` through
  the attribute the class holds, once until `_bundled_lexicon.cache_clear()`.
  The crate's registry core asks the `Builders` hook for it once per registry.

## Files

Every file this area owns matches a pattern of `export/owners.d/tools.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/tools.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/tools.toml`, `export/gate/log_messages.d/tools.toml`,
`export/gate/gate.d/tools.toml` (its checks) and `export/facade/native.d/tools.toml` (the
names the extension builds for its modules).
