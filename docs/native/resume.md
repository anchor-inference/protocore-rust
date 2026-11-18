# Native port: area `resume`

Resume, background work, skills, live control.

Written by this area only (`export/owners.d/resume.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

### Modules of the area

| Module | Crate | Binding | Facade |
|---|---|---|---|
| `skill_index` | `runtime/skill_index.rs`: `CatalogRender` (the render split where the reference awaits the counter), `derive_skill_index_budget_tokens` (refuses a non-finite product as `int()` does) | `bind/resume/skill_index.rs`: `render_skills_catalog` is a native coroutine that awaits the caller's counter on the caller's loop | every name native |
| `rules_activation` | `runtime/rules_activation.rs`: paths read as `PurePosixPath` (`//` is its own root), bodies cut by code point with Python's slice rules | `bind/resume/rules_activation.rs`: `RuleFile` (frozen slotted dataclass), the seven functions | every name native |
| `live_control` | `runtime/live_control.rs`: `QueuedPrompt`, `QueueEntry` (dict, item, or another object of which only `text` is read), `LiveQueues` (restore, queue, withdraw, promote, load, merge), the placement | `bind/resume/live_control.rs`: `QueuedPrompt`, `QueueSync`, `QueueMerge`, every function; slots `_steer_queue`, `_follow_up_queue`, `_queue_sync` over `EngineState::live_queues` | every name native |

### The engine (`#[pymethods]` of the area on `QueryEngineCore`, `bind/resume/engine_methods.rs`)

- `snapshot()` — the engine's snapshot seam (`EngineSnapshot`, its history cache), payload as a dict.
- `queued`, `queue_input`, `withdraw_queued`, `promote_queued`, `load_queued`, `merge_queued` — the module functions of `live_control`, as the pin's methods call them.
- `resume_from_snapshot(snapshot)` — `migrate_snapshot` (the snapshot area's) when the coroutine is made, then `runtime/query_engine/resume.rs` on the bridge (`host_awaitable`), then the host's config takes the resumed `model_name` and calibration (`dataclasses.replace`, `rc.model_copy`).
- Slot `_provider_chain_advances` over `EngineState::provider_chain_advances`.

### `resume_from_snapshot` (`runtime/query_engine/resume.rs`)

The reference's order (`query_engine.py:3622-4263`): delivery binding, run identity, deadline clock, tree ledger, every parse (history, state, turn count, usage, anchor, continuity, step settings, compaction, interrupts, run cause), then the provider chain (`_restore_provider_chain_position` before `self.history = …`, `:3773-3776`), then the mutations. A refusal (`ResumeError::Refused` → `ValueError`) leaves the engine as it was. A stored `AWAITING` with no pending interrupt is `ResumeError::UnwitnessedAwait` → `UnwitnessedAwaitError`, raised as the pin raises it: after the history (persisted marker forgotten), state, turn count and interrupts were assigned (`:3775-3791`).

**The clock.** The binding runs the resume with the host's clock (`PyClock`: `time.time()` / `time.monotonic()` read from Python, patched or not) and leaves it installed on the engine: the re-anchor of the run's start (`:3694-3699`), the snapshot's `run_deadline_elapsed_seconds`, the deadline and the stamp of the next run read what the reference reads. An engine that was never resumed reads `SystemClock` (the same `CLOCK_MONOTONIC` base, but not a patched `time`).

The run state is read in from the host's object before the restore (`pull_from_host`) and written back after it (`push_to_host`): the restored ledger and tree budget are what `run_state.run_work_ledger` / `subagent_tree_budget` read, and a live tree budget the host holds is kept.

A field the native engine does not hold (`unheld_fields()`: longfile, pending reads, preconditions, soft stop, intents, lanes, rules, grants, spans, discovered tools, last request manifest, …) is restored only when it carries the value a fresh engine writes; any other value is `TurnError::Unbuilt("resume", "resume_from_snapshot of a snapshot carrying <field>")`, raised before the first change.

The verification lifecycle (`:3838-3850`) is restored through `QueryEngine::replace_verification_lifecycle`; one not bound to this engine resumes `failed` with `restore_error = "verification snapshot run binding failed"`, and a snapshot without the key resets it.

The circuit breaker's notice latch and pre-trip streak (`circuit_breaker_notified_tools`, `circuit_breaker_streak`) and the self-verify latch and counter (`pre_terminal_self_verify_used`, `self_verify_extra_turns_used`) are live: the snapshot writes them from their slots (`RoundState::snapshot_fields()`, `SelfVerifyState`), and a resume reads them back as the pin does (`query_engine.py:3883-3888`, `:3930-3958`: only string entries, only a well-shaped streak with an integer count ≥ 0, else none).

The chain (`_restore_provider_chain_position`, `:3543-3620`): no chain and a demotion → refused; a chain and `walked > advances` → refused; a demotion is re-seated by walking the chain forward from where it stands (`advance(reason="snapshot_restore")`, refused when the chain is exhausted or lands on another rung), the provider swapped (`self.llm = chain.current()`, the host's `engine.llm` follows), `provider_chain_advances` set, and a rung other than the one the chain stood on is announced by the next drive as `model_changed` with reason `snapshot_restore`.

### Seams of the turn the area builds (`runtime/query/{resume,skills,background}.rs`)

- `restore_queued_items`, `inject_steer_into_history`, `inject_follow_up_into_history` — on `EngineState::live_queues`.
- `reload_live_control` / `persist_live_control` — the host's seam awaited with the engine (`EngineHost::call_attr_with_engine`), as `await reloader(engine)`.
- `run_catalogue_blocks` / `ensure_run_skill_catalog` — the enabled skills plus the project's pinned ones the store still has enabled (`list_enabled_subset`), rendered once per run (`CatalogRender`, the provider's `count_tokens` or one token per four characters), the drift against a resumed digest reported; `_ensure_run_skill_catalog` and `_run_catalogue_blocks` are native functions of the query module.
- `load_triggered_skill_bodies` — every `<command-name>` of this turn's user message resolved (a direct load, else `list_subset` and a load by id) into the slot `SkillLoadedBundles`, which the context build reads.
- `background_wake_events` — the pool's finished work as one wake turn, and a detached pool (no pool bound for recorded commands, a session not re-attached, commands not re-adopted) reported once per run.
- `answer_pending` — the engine's coroutine and the module's function.
- `resume(engine, snapshot, ...)` — an async generator (`bind/resume/entry.py`, the shape the reference's is) over native steps; the resolution map and the approved-call drives it reaches are still `Unbuilt` (`resume_interrupts`, `resume_approved_tool`: they dispatch a preapproved call, which the dispatch area does not offer yet).

### The snapshot (`runtime/query_engine/snapshot.rs`)

`engine.snapshot()` (`query_engine.py:3164-3541`): the pin's flat mapping, key for key and in order (103 keys). Before it is built the run state is read in from the host's object (on a drive `pull_from_host`, from Python `native_handle`), so a ledger or tree budget the host put on `run_state` is what `run_scoped_state` states, and the ledger `ensure_run_work_ledger` mints is put on the host's object after. An allowance of the host's own type (not the native `RunWorkLedger` / `SubagentTreeBudget`) is refused (`SnapshotGap::ForeignAllowance`, `Unbuilt`). The queues are written from `EngineState::live_queues` (`list(self._steer_queue)`; an entry that is not a dict is refused, the pin would write a non-JSON object), `provider_chain_advances` from the state.

**The history travels shared.** `SnapshotSource::snapshot_shared` gives a `SharedSnapshot` (`ports/snapshot.rs`): every other field built, `history` a `null` placeholder at its place, the history held as `HistorySnapshot` beside the engine's `HistoryJsonCache`. The turn persists it as a `SnapshotEvent` (`EventStream::emit_snapshot`): the default implementation hands every stream the materialized `Event` (a host's, enterprise's: byte for byte what a whole snapshot gives); the native `InMemoryEventStream` keeps it as it came and dumps the history on the first read, outside its lock. Checks: `tests/resume_snapshot_shared.rs` (default stream, in-memory store, subscription replay = `emit(snapshot_with)`), the golden test compares `snapshot_shared(..).materialize()` with `snapshot()` on all 12 cases.

## Known differences

- `compaction.summarised_turn_ids` of `engine.snapshot()` is the pin's order (a `set` of the ids made in the order they were summarised, listed); in the `state_snapshot` event the turn persists itself, where no Python object is made, it is the order they were summarised, where the pin's follows the string hash (`PYTHONHASHSEED`); every reader uses membership only.
- A list read off the native engine's queue slots is a new list: `engine._steer_queue.append(x)` does not reach the engine, an assignment does. An entry that is neither a dict nor a `QueuedPrompt` is refused at the assignment (`TypeError`) rather than lost on the next read.
- `engine._queue_sync` read off the native engine is a new `QueueSync` with the engine's records; changing its lists in place does not reach the engine.
- `snapshot()` from Python outside a drive reads the chain's rung and the pool's unfinished commands off the host's objects (`HostReads`), as the reference does.
- A resume does not update the context manager's copy of the rc (`self.context_manager.update_rc`, the context-manager area's).
- `render_skills_catalog` reads `entry.name` / `entry.description` as strings; the reference would sort and format any objects.

## Measured

Release, shared host (load 19–25), `bench/turn_bench.py --impl wheel --only turn`, cold (a fresh engine per turn), medians:

| | h=0 | h=1k | h=3k |
|---|---|---|---|
| before (`71524d1`) | 9.6 ms | 14.8 ms | 28.5 ms |
| after (`17d0e89`, two runs) | 5.2 / 1.6 ms | 12.8 / 8.6 ms | 12.6 / 3.5 ms |

The crate alone (`tests/resume_turn_bench.rs`, `--release -- --ignored`): 0.95 / 10.2 / 29.4 ms → 1.0 / 1.8 / 3.7 ms. The cold snapshot itself is unchanged (`to_json` of 3 000 messages, 14–30 ms under that load); the turn no longer pays for it.

`engine.snapshot()` from Python at 3k: 25–27 ms (the payload converted to Python objects message by message); the approved target for a repeated snapshot (≤ 5 ms) is not met.

## Checks

| What | Where |
|---|---|
| golden from the pin (12 cases) | `export/gate/golden_cases/resume_snapshot.py` → `export/gate/golden/resume_snapshot.jsonl`; `tests/resume_snapshot_golden.rs` |
| shared snapshot = whole snapshot | `tests/resume_snapshot_shared.rs` |
| resume round trip, refusals | `tests/resume_from_snapshot.rs` |
| cold turn and snapshot timing | `tests/resume_turn_bench.rs`, `tests/resume_snapshot_bench.rs` (`--release -- --ignored`) |
| modules on the wheel, method lookup before the fallback | `crates/protocore-py/tests/test_resume_engine_methods.py` |

## Files

Every file this area owns matches a pattern of `export/owners.d/resume.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/resume.toml`, `export/gate/native_exceptions.d/resume.toml`,
`export/gate/log_messages.d/resume.toml`, `export/gate/gate.d/resume.toml` and
`export/facade/native.d/resume.toml`.
