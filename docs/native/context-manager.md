# Native port: area `context-manager`

The context manager and session compaction.

Written by this area only (`export/owners.d/context-manager.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

| Module | Rust | Binding | State |
|---|---|---|---|
| `runtime/context/manager.py` | `runtime/context/manager.rs` | `bind/context_manager/manager.rs` | translated |
| `runtime/context/session_memory.py` | `runtime/context/session_memory.rs` | `bind/context_manager/session_memory.rs` | translated |
| `runtime/context/session_compaction.py` | `runtime/context/session_compaction.rs` | — | not yet: the facade binds stand-ins |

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
- `run_compaction` / `force_compaction` are native coroutines over the bridge's
  trampoline. When the pass ends, the history list is rewritten in place only if it
  changed (the caller's objects for the messages left alone), and the state is written
  back as the pin leaves it: counters assigned, `blob_refs_created` extended, new
  `summarised_turn_ids` and `failed_anchor_keys` objects when tier 2 returned, the fold's
  ids added in place otherwise.
- Messages are read through `shared_message` (no copy for native messages), so the
  manager's estimate cache keeps its entries across calls.
- `ContextBundle` and `FoldResult` are field-only dataclasses the facade copies;
  `ArtifactLedger` and `SessionMemory` are native classes whose fields hold the objects
  assigned to them.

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
