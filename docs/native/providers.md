# Native port: area `providers`

Pure providers, provider chain, in-memory test adapters.

Written by this area only (`export/owners.d/providers.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Every name of `protocore.providers.{chain,context_window,spend,text_tool_calls}` is built by
the extension (`export/facade/native.d/providers.toml`); the facade keeps the pin's Protocols,
enums, exceptions and the field-only dataclasses `FoundWindow`, `ResolvedWindow`,
`SpendEstimate`, `SpendSettlement`, `ParsedText` (`dataclass_python`).

`protocore.tests_support` (`__init__`, `adapters`, `runtime`) is the pin's three files, byte for
byte (`pin_python_modules` of the fragment): a host builds its durable memory and workspace over
`InMemoryMemory` and `InMemoryWorkspace` and writes `self._store` and `self._counter`, and a
scripted provider appends to `self._calls`, so every adapter, its private state and its
subclassing are the pin's own. `test_providers_tests_support_parity.py` plays such a host's
memory and workspace and `vars()` of every adapter on the pin and on the wheel.

The engine does not accelerate these Python doubles: a turn on them calls their methods as it
calls any host's (the text turn of `test_integration_text_turn.py`: 14 inline calls of the
engine, plus 6 provider steps and 2 emits of the pin's adapters). The extension keeps native
twins of six of them in the private namespace `protocore._rs._testing` -
`InMemoryLLMProvider`, `InMemoryBlobStore`, `InMemoryEventStream` (the engine takes these three
as its native ports when the object is exactly that class with nothing set on the instance),
`InMemoryHookManager`, `InMemorySkillStore`, `InMemoryToolRegistry` - for the engine's own tests
and the benchmark's native lane. They are not part of the package's surface, the facade or the
member parity check.

### The crate (`crates/protocore/src/providers`, `src/tests_support`)

- `providers::text_tool_calls`: `TextToolCallGuard<G>` over a `TextToolCallGrammar` whose
  methods may fail and whose calls are the grammar's own type (the binding mixes the native
  `DsmlGrammar` with a host's grammar object), `DsmlGrammar`, `dsml_guard`. Golden:
  `export/gate/golden/text_tool_calls.jsonl` (495 cases recorded on the pin by
  `export/gate/golden_cases/text_tool_calls.py`, replayed by
  `tests/providers_golden_text_tool_calls.rs`; gate.d check `golden_text_tool_calls`).
- `providers::spend`: `ModelPricing` (`cost`, `estimate`), the admission's values,
  `budget_error`.
- `providers::chain`: `ChainState<P>` (the cursor and the walk of `advance` as explicit steps,
  so a host awaiting its own factories drives the same walk) and `ListProviderChain`, a
  `ProviderChain` port over `LlmProvider`s and async factories. The walk holds a turnstile
  (`tokio::sync::Semaphore` with one permit) across the factory's await, as the reference
  holds its `asyncio.Lock`: it guards no data (the cursor is a `LevelLock` taken only in
  synchronous closures, never across an await), it is taken with no native lock held, and an
  `advance` dropped while a factory waits gives it back
  (`an_advance_dropped_while_a_factory_waits_frees_the_turn`).
- `providers::context_window`: refusal phrasings, listing walks (by index, so a host gets its
  own rows back), `fnmatch` patterns, `WindowTable`, `WindowCatalogue`,
  `windows_from_catalogue`, `decide`, and `ResolverState` (the resolver's caches; the probe,
  the clock and the per-model lock are the caller's).
- `tests_support::adapters`: `InMemoryLLMProvider` (`LlmProvider`), `InMemoryBlobStore`
  (`BlobStore`), `InMemoryEventStream` (`EventStream`, the tail woken by a `Notify`),
  `InMemoryHookManager` (`HookManager`); clones of one are the same store.

### The binding (`crates/protocore-py/src/bind/{providers,adapters}`)

- `adapters/asyncdef.rs`: a descriptor that puts a native body on a class as an `async def`
  (or async generator) `inspect` recognises, with the reference's signature - the
  conformance suites check exactly that.
- `adapters/then.rs`: a native coroutine written as steps that await host awaitables
  (delegating to `__await__`, so cancellation reaches the awaitable being waited on).
- `adapters/{llm,stores,records,registry}.rs`: the native twins of `protocore._rs._testing`.
  The LLM, blob, event and hook twins wrap the crate's stores; the skill store and the tool
  registry keep the host's contract objects as given, in native maps. Model values cross
  through `types::pydantic::{read_model, wrap_model}`.
- `ListProviderChain.advance` and `ContextWindowResolver.resolve` are native coroutines over
  the crate's state that wait for an `asyncio.Lock` and await the host's factory / probe.
- The twins' state is native: reading a private name of the pin's class on a twin
  (`_queue`, `_store`, ...) is `UnbuiltError` naming it (`adapters::llm::missing_attr`); the
  twins are the engine's test doubles, not the pin's adapters.

## Where it stops

- Every contract value (`LLMStreamEvent`, `LLMRequest`, `BlobMetadata`, `Event`, `HookSpec`,
  `Session`, `Run`, `MemoryRecord`, `WorkspaceUnit`, `TaskRecord`, ...) is the types area's
  Python object; until it is built, a call that makes or reads one meets its stand-in.
- Ports in the crate exist for LLM, blob, events, hooks and the chain only; a Rust host has
  no native double of the other stores.

## Checks

- `cargo test -p protocore --lib -- providers tests_support`; the golden replay
  `cargo test -p protocore --test providers_golden_text_tool_calls`.
- `scripts/unit_gate.sh providers` (subset: 6 files, 153 nodes).
- The conformance package, outside `tests/`: in the gate's wheel venv,
  `python -m pytest -p no:cacheprovider --pyargs protocore.conformance` (run from a directory
  outside the pinned tree).

## Files

Every file this area owns matches a pattern of `export/owners.d/providers.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/providers.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/providers.toml`, `export/gate/log_messages.d/providers.toml`,
`export/gate/gate.d/providers.toml` (its checks) and `export/facade/native.d/providers.toml` (the
names the extension builds for its modules).
