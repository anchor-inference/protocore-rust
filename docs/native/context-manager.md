# Native port: area `context-manager`

The context manager and session compaction.

Written by this area only (`export/owners.d/context-manager.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

| Module | Rust | Binding | State |
|---|---|---|---|
| `runtime/context/manager.py` | `runtime/context/manager.rs` | `bind/context_manager/manager.rs` | translated |
| `runtime/context/session_memory.py` | — | — | the pin's file (`pin_python_modules`), see below |
| `runtime/context/session_seed.py` | — | — | the pin's file (`pin_python_modules`), see below |
| `runtime/context/session_compaction.py` | `runtime/context/session_compaction.rs` + `session_compaction/{ladder,format,run,cancellable}.rs` | `bind/context_manager/{records,session_compaction}.rs` | translated (`_Run`, `_guard` bound as stand-ins) |

### The manager

- `ContextManager` (crate) keeps the discovered tools, the run's own `TokenEstimator`
  and the constants snapshot (`update_rc` swaps it). `build_context`,
  `current_prompt_tokens`, `needs_compaction`, `needs_emergency_compaction`,
  `has_proactive_work`, `run_compaction`, `force_compaction` follow the pin.
- A pass calls the tiers of the context area (`runtime/context/compaction`) through
  `PassTiers`; `NativeTiers` calls them directly, `with_tiers`/`pass_with` put other
  tiers in. That is how the crate tests replace the reference's patches of
  `protocore.runtime.context.manager.run_*` (`export/gate/native_exceptions.d/context-manager.toml`,
  `crates/protocore/tests/context_manager_pass.rs`).
- The summariser of a pass is a `CompactionModel` the caller builds: its timer runs the
  deadline from `LoopConstants` (`compaction_summary_timeout_seconds`, or the ladder's
  `deadline_for`), and the units of one batch are one `gather` of the tier, at most
  `compaction_summariser_parallelism` at once. The binding builds it on the drive
  (`PyLoopTimer`), so each call of a batch is a host task of its own (`docs/native/bridge.md`).
- A tier's `Exception` is caught as the pin's `except Exception` does; a cancellation or
  another `BaseException` ends the pass. Exhaustion is `PassError::Exhausted`, with the
  tier's exception as the cause.

### The binding

- `ContextManager` keeps the objects it was built with (`_rc`, `_blob_store`,
  `_compaction_llm`, `_prompts`, `_tool_roles`) and has an instance `__dict__`, so a test
  may set attributes on it. `_compaction_llm` may be reassigned; a pass reads it when it
  starts.
- The native turn calls the crate's manager directly, not the methods of this object. So a
  manager an engine holds (`engine.context_manager`, or one assigned to it) refuses a method
  replaced on the instance (`engine.context_manager.run_compaction = fake`,
  `monkeypatch.setattr(manager, "has_proactive_work", ...)`) with `UnbuiltError`, and the
  engine refuses a manager that already has a replaced method on the instance or a subclass
  that redefines one (`PyContextManager::hold_for_engine`). Data attributes, the
  `_compaction_llm` setter and a manager no engine holds are unaffected.
- `build_context` replaced on the manager object or on its class (or redefined by a
  subclass) is taken, as the pin takes it: the pin's turn calls
  `engine.context_manager.build_context(history=, tools=, system_prompt_sections=,
  skill_index_block=, skills_loaded=)` for every request (`query.py:2713`, `:2759`,
  `:4967`, `:6573`). The turn settles once, when it opens, whether the method is
  replaced (`EngineCell::host_build_context`); a turn without a replacement builds its
  context natively and pays nothing more. With one, every request is built from the
  bundle it returned (`EngineHost::host_build_context_call`, a sync call through the
  drive's trampoline): its `messages`, `tools`, `system_prompt_sections` and
  `active_language` are the request's, estimated as the request is, and the request
  manifest is made from that request. The keywords, their order and values are the pin's:
  `history` is a list of the history's own message objects (a copy made by eviction is a
  new one), `system_prompt_sections` is `engine.config.system_prompt_sections`,
  `skills_loaded` is `engine._skill_loaded_bundles`. Any object with those five fields is
  taken as the bundle; one without a field is `TypeError` naming it. The request's output
  budget is the bundle's `budgets.max_context` times `llm_output_max_tokens_ratio`
  (`query.py:5072-5075`), and the Deep plan's cap reads the same figure
  (`loop_strategies.py:929`); a turn without a replacement takes it from
  `derive_budgets` of the manager's own rc (`manager.py:335`), so a manager the host made
  with another window, or a config replaced after the engine made its manager, sizes the
  output as on the pin. After Deep's planning turn the rebuild is handed the surface the
  first build was, not what a bundle kept of it (`query.py:2759-2765`). The tool objects
  the replacement is handed are made once per surface: while the surface and the facade's
  `ToolDefinition` class stay the same, every round hands the same objects, and the
  extension's own definitions it returns are read back without a dump. An exception of
  the replacement is the turn's, as on the pin. Tests: `test_context_manager_host_build_context.py` (against the
  pin through `test_context_manager_build_probe.py`).
- `run_compaction` / `force_compaction` are native coroutines over the bridge's
  trampoline. When the pass ends, the history list is rewritten in place only if it
  changed (the caller's objects for the messages left alone), and the state is written
  back as the pin leaves it: counters assigned, `blob_refs_created` extended, new
  `summarised_turn_ids` and `failed_anchor_keys` objects when tier 2 returned, the fold's
  ids added in place otherwise.
- Messages are read through `shared_message` (no copy for native messages), so the
  manager's estimate cache keeps its entries across calls.
- `ContextBundle` is a field-only dataclass the facade copies.

### Session memory and session seeding

`runtime/context/session_memory.py` and `runtime/context/session_seed.py` are library code a
host calls between runs, to seed a session's next run from its raw turns and fold what it no
longer carries; the turn never calls them. The facade keeps the pin's files byte for byte
(`pin_python_modules` in `export/facade/native.d/context-manager.toml`), so their classes,
constants and helpers are the pin's own, and the crate has no translation of them
(`UNTRANSLATED` in `export/scripts/gen_source_map.py`). What they need of the turn is native:
the re-mask of a seeded turn by in-run compaction, `SESSION_SEED_MASKED_FORM_METADATA_KEY`,
`MAX_SESSION_SEED_CACHE_ENTRIES` and the constants. A translation, for a host that runs without
Python, replaces the entries when it is written; until then
`crates/protocore-py/tests/test_context_manager_private_names.py` checks that the installed
modules are the pin's files and that `protocore.runtime.context` exports what the pin's does.

Two upstream nodes build messages holding unpaired surrogates, which a message of the wheel
refuses where it is built (docs/substitution.md); they are excepted in
`export/gate/native_exceptions.d/context-manager.toml`, and
`crates/protocore-py/tests/test_context_manager_session_seed_encodes.py` checks the rest of
their property.

### Session compaction

`compact_session` is the crate's (`session_compaction/run.rs`), pure with respect to storage.

- **Parts.** A history longer than `chunk_tokens` is split on line ends; each part is a
  branch of one fail-fast `gather`, at most `parallel_calls` past a gate. The first part to
  fail ends the gather and the rest are detached, as `asyncio.gather` leaves them running.
  Notes are merged in rounds (`_pack`, at least two to a group), the last merge made onto
  the previous summary.
- **A call.** `_Run.request`: a refusal that is not retryable, and a rate limit or a quota
  verdict, go back to the ladder at once; a transient one is asked again after each of
  `retry_pauses`; a stall (`TimeoutError`) gets one more try at twice the deadline. The
  deadline is the loop's clock (`PyLoopTimer`), the pause is `sleep` of the host, else the
  loop's.
- **The cancel event** is raced against every call (`_guard`, the crate's `Guard`): set
  first, the call is interrupted, awaited, and `SessionCompactionCancelled` raised. The
  drive's own cancellation interrupts both and ends with the cancellation.
- **Host callbacks.** `render`, `decorate` (sync) go through `Drive::inline_blocking`,
  `progress`, `sleep` and `cancel.wait()` through `Drive::inline`. Messages in `render`
  and `decorate` are the caller's own objects, and `SessionCompaction.source`, `carried`
  and `tail` are the objects of the history passed in (`applies_to` compares them by `is`).
- **`SummariserLadder`** is a native class: `complete_text` runs the crate's ladder over the
  rungs' providers (each asked for its own model, the per-call deadline on the loop's clock,
  `fallback()` read at the time of use); `stream_with_tools`, `complete_structured` and
  `count_tokens` go to `fallback()`. Its request and response cross as the facade's models
  (a rung's provider sees an equal `LLMRequest`, not the caller's object).
- **Dataclasses** (`SummaryPrompts`, `SessionCompactionSettings`, `Summariser`, `SummaryInput`,
  `CompactionProgress`, `SessionCompaction`, `CompactionHold`, `CompactionHoldPolicy`) are
  frozen native records (`records.rs`): `__init__` binds arguments as a dataclass does, eq,
  hash and repr over the fields, `FrozenInstanceError`, `dataclasses.fields/replace/asdict`.
- **Known differences.** `str.format_map` over the prompts is the part of the format
  mini-language a prompt plausibly uses (`format.rs`): an attribute or index on a field
  (`{a.b}`) is refused with `ValueError` rather than rendered. `2 ** (failures - 1)` of the
  hold is a float power: it saturates at infinity where Python raises `OverflowError` past
  1023 failures in a row.

Tests: `crates/protocore/tests/context_manager_{session_compaction,ladder}.rs`,
`crates/protocore-py/tests/test_context_manager_session_compaction.py` (the pure functions
against the values the pinned module gives).

### Tier functions the host replaced

The pin's manager looks `run_tier1_truncation`, `run_tier2_summarisation`,
`run_tier3_fold` and `run_floor` up in its module at every call, so
`monkeypatch.setattr("protocore.runtime.context.manager.run_floor", ...)` changes a
pass. The binding does the same (`bind/context_manager/replaced.rs`): when a pass starts it
compares the four names of the facade's `manager` module with the extension's own
(`protocore._rs.runtime.context.compaction`), and for a tier that is another object it calls
the host's function in place of the crate's, with the arguments the pin passes
(`manager.py:402, 637, 657, 708`: keywords for the first three, the history and the
constants positionally for the floor) and the caller's own objects (`_rc`, `_blob_store`,
`_tool_roles`, `_prompts`, the history list, the state). The pass's view of the history is
written to the caller's list before the call, so the function sees what earlier tiers did.
What it raises is taken as the pin takes a tier's error (`except Exception`: charged, the
pass goes on; `BaseException`: ends the pass). Tests: `test_context_manager_replaced_tiers.py`.

**Known difference.** A replacement that *returns* is not carried: the pass works on its
own copy of the history, the state and the ledger and writes them back when it ends, so a
result the function builds and the edits it makes in place would be lost. Such a pass ends
with `protocore._rs.UnbuiltError` (a `BaseException` to `except Exception`, so it is not
read as the tier failing) naming the function. A fault injected into a tier, which is what
the pin's tests do, raises and is carried in full. The `state` a replacement is given holds
the values from before the pass (its fields are written back when the pass ends); the
`ledger` is a copy.

The scanner of the gate (`export/scripts/scan_monkeypatch.py`) still classes these targets
as native and asks for the exceptions of `native_exceptions.d/context-manager.toml`; the
five nodes of the area pass on the wheel with them, and the crate tests
(`tests/context_manager_pass.rs`) keep covering the pass without Python.

### Measured

Median milliseconds per call, the release wheel against the pin on the same Python, with a
1 M-token window and a mixed history (text, tool calls and results). `tokens cold` is
`current_prompt_tokens` on a fresh manager (nothing cached), `tokens warm` the same call
again on the same history; the benchmark script is not part of this repository:

| size | build_context | tokens cold | tokens warm | needs_compaction |
|---|---|---|---|---|
| 3 000 pin | 0.027 | 186.0 | 3.16 | 2.98 |
| 3 000 wheel | 0.024 | 2.55 | 0.22 | 0.21 |
| 8 000 pin | 0.065 | 368.6 | 358.3 | 555.8 |
| 8 000 wheel | 0.059 | 8.46 | 0.71 | 0.53 |

## Files

Every file this area owns matches a pattern of `export/owners.d/context-manager.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/context-manager.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/context-manager.toml`, `export/gate/log_messages.d/context-manager.toml`,
`export/gate/gate.d/context-manager.toml` (its checks) and `export/facade/native.d/context-manager.toml` (the
names the extension builds for its modules).
