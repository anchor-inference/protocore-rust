# Native port: area `resume`

Resume, background work, skills, live control.

Written by this area only (`export/owners.d/resume.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `engine.snapshot()` (`query_engine.py:3164-3541`, with `_live_background_task_ids`)
  is native: `crates/protocore/src/runtime/query_engine/snapshot.rs`.
  - `EngineSnapshot` is the engine's `SnapshotSource` (`EngineSeams::snapshot`);
    `snapshot(&engine)` and `snapshot_with(cx, &engine)` are the free functions,
    `snapshot_gap(&engine, with_cx)` says why one would refuse.
  - The payload is the pin's flat mapping, key for key and in order (103 keys,
    `verification` only for a non-default lifecycle): `schema_version` first,
    `last_heartbeat_ms` at the top level.
  - Every field comes from the config, the `EngineState` (including what a
    model round leaves: step settings, skill catalogue, tool deferral, stall
    clock, request overhead, prompt anchor, calibration model, rules mark), the
    run state, the stop flag, the engine clock, and on a drive the background
    pool and the provider chain through the drive's `CallCx`.
  - A field the native engine does not hold is its constructor value only when
    every writer of it in the pin sits behind a step the native turn refuses
    with `Unbuilt` (circuit breaker, longfile, pending reads, live control,
    soft stop, verification, compaction, …).
- Everything else of the area (resume / `from_snapshot`, background work, skills,
  live control) is not translated yet: its modules are doc lines naming their
  source, and the facade binds stand-ins for its names.

## Where the snapshot refuses (`SnapshotGap`, `TurnError::Unbuilt`)

| Gap | Area that closes it | Why |
|---|---|---|
| `BackgroundPool` / `ProviderChain` without a `CallCx` | — | `snapshot(&engine)` outside a drive cannot call the port; the turn uses `snapshot_with` |
| `DiscoveredTools` | context-manager | `context_manager.discovered_tool_state()` of a config that seeds it |
| `HostAttribute(name)` | resume / engine-surface | the host set a private attribute the snapshot reads (`HOST_SNAPSHOT_ATTRS`) |

## Known differences

- The ledger is minted with the crate's `run_work_budget::RcAllowances` (a
  `SharedRunWorkLedger`).
- `run_scoped_state` is composed outside the run state's lock:
  `RunScopedData::to_snapshot()` reads `SubagentTreeBudget::in_use()` (a
  `Level::Cell` lock) under the run state's own `Level::Cell` lock, a
  lock-order panic once a tree budget exists (reported to contracts-core).
- `compaction.summarised_turn_ids` is listed **sorted**. The pin writes
  `list(self.compaction_state.summarised_turn_ids)` (`query_engine.py:3222`): the
  iteration order of a `set[str]`, which follows the string hash and so changes with
  `PYTHONHASHSEED` (random per process by default). The pin's own snapshot of the same
  state therefore differs from process to process in this list's order alone, and no
  byte-exact order exists to match. Sorting is safe for `from_snapshot`: the pin reads
  the list back as `set(compaction.get("summarised_turn_ids", []))` (`:3760`), and
  every reader of it uses membership only (`compaction.py:1983, 2237, 2337, 2726`). The
  golden cases carry no summarised turn (a compaction is refused by the native turn), so
  they do not depend on the hash seed.
- `provider_chain_advances` is 0: only the stream area's recovery advances a chain.

## Checks

| What | Where |
|---|---|
| golden from the pin (11 cases: fresh, child/rc, gated, admitted, admitted+stop, answered history, 60- and 23-message histories, a text turn, a text turn then `rearm()`, a text turn with usage) | `export/gate/golden_cases/resume_snapshot.py` (`--check` in `gate.d/resume.toml`) → `export/gate/golden/resume_snapshot.jsonl` |
| byte parity (`python_compact_json`) and the gaps | `crates/protocore/tests/resume_snapshot_golden.rs` |
| repeated snapshot over 1k / 3k messages | `crates/protocore/tests/resume_snapshot_bench.rs` (`--release -- --ignored`) |

`EngineSnapshot` keeps the serialised history between snapshots
(`HistoryJsonCache`: each message's `Arc` with its dump; the longest common prefix by
pointer is reused, the rest dumped again). Holding the `Arc` keeps the pointer from
being reused and makes an in-place change impossible (`make_mut` copies a shared
message). The free `snapshot(&engine)` dumps everything.

Measured (release, one core, shared host at load ~9, medians of 51; the history of the
generator's shape):

| | 1k | 3k |
|---|---|---|
| uncached `snapshot()` → `Value` | 1.0–1.5 ms | 3.3–5.6 ms |
| repeated, one message more (the seam, cached) | 0.45 ms | 1.6 ms |
| payload to JSON text | 0.6 ms | 2.4 ms |
| pin `engine.snapshot()` | 7.5–8.1 ms | 25–27 ms |

The conversion of the payload to Python objects (the binding's) is not in these numbers.

## Files

Every file this area owns matches a pattern of `export/owners.d/resume.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/resume.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/resume.toml`, `export/gate/log_messages.d/resume.toml`,
`export/gate/gate.d/resume.toml` (its checks) and `export/facade/native.d/resume.toml` (the
names the extension builds for its modules).
