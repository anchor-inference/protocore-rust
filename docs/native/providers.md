# Native port: area `providers`

Pure providers, provider chain, in-memory test adapters.

Written by this area only (`export/owners.d/providers.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Every name of `protocore.providers.{chain,context_window,spend,text_tool_calls}` and
`protocore.tests_support.{adapters,runtime}` is built by the extension
(`export/facade/native.d/providers.toml`); the facade keeps the pin's Protocols, enums,
exceptions and the field-only dataclasses `FoundWindow`, `ResolvedWindow`, `SpendEstimate`,
`SpendSettlement`, `ParsedText` (`dataclass_python`).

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
- LLM, blob, event and hook adapters wrap the crate's stores; model values cross through
  `types::pydantic::{read_model, wrap_model}`.
- Sessions, runs, todos, search, skills, the tool registry, the work pool and handle, agent
  dispatch, memory, workspace, the request-manifest sink and the replay provider keep the
  host's contract objects as given (identity and `model_copy` as in the reference), in native
  maps; their keys, filters, gates, rankings, quotas and orders are native.
- `ListProviderChain.advance` and `ContextWindowResolver.resolve` are native coroutines over
  the crate's state that wait for an `asyncio.Lock` and await the host's factory / probe.
- `InMemoryHookManager.invocations` is one Python list for the life of the manager, as the
  reference's attribute is: what a host appends to it (a replaced `invoke` recording its call)
  stays, and the invocations the native manager recorded since the last read are appended to
  it, in order, whenever it is read. An assignment replaces the list. The LLM provider's
  `_calls` is such a list too, and `calls` is `tuple(self._calls)`, so a subclass whose
  `stream_with_tools` appends to it is what `calls` reads.
- The reference's private state of the in-memory LLM provider, blob store, event stream and
  hook manager (`_queue`, `_store`, `_streams`, `_specs`, … as their `__init__`
  sets it, `tests_support/adapters.py`) is the native adapter's; reading one of those names is
  `UnbuiltError` naming it (`adapters::llm::missing_attr`), any other missing name the
  ordinary `AttributeError`.

## Where it stops

- Every contract value (`LLMStreamEvent`, `LLMRequest`, `BlobMetadata`, `Event`, `HookSpec`,
  `Session`, `Run`, `MemoryRecord`, `WorkspaceUnit`, `TaskRecord`, ...) is the types area's
  Python object; until it is built, a call that makes or reads one meets its stand-in.
- Ports in the crate exist for LLM, blob, events, hooks and the chain only. Session, run,
  todo, search, skill, tool-registry, agent-dispatch, memory and workspace doubles live in
  the binding over Python objects: a Rust host has no native double of them yet.
- `InMemoryWorkspace.write`'s `lifecycle` defaults to `None` in its declared signature and
  is read as `DEFAULT_WORKSPACE_LIFECYCLE` at the call (the contract module imports the
  extension, so the declaration cannot name it while the extension loads).
- `IBlobStore` is an `ABC`: the native blob store is registered as its virtual subclass the
  first time one is made.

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
