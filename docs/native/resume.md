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
| `live_control` | `runtime/live_control.rs`: `QueuedPrompt`, `QueueEntry` (dict, item, or another object of which only `text` is read), `LiveQueues` (restore, queue, withdraw, promote, load, merge, `note_placed`), the placement; the write-back's `consumed` is exactly what the `queue_update` events named (`QueueSync::placed`), so items a stop handed back stay in the store | `bind/resume/live_control.rs`: `QueuedPrompt`, `QueueSync`, `QueueMerge`, every function; slots `_steer_queue`, `_follow_up_queue`, `_queue_sync` over `EngineState::live_queues` | every name native |

### The engine (`#[pymethods]` of the area on `QueryEngineCore`, `bind/resume/engine_methods.rs`)

- `snapshot()` — the engine's snapshot seam (`EngineSnapshot`, its history cache), payload as a dict.
- `queued`, `queue_input`, `withdraw_queued`, `promote_queued`, `load_queued`, `merge_queued` — the module functions of `live_control`, as the pin's methods call them.
- `resume_from_snapshot(snapshot)` — at the coroutine's first step, as the reference's body: the input budget, then `migrate_snapshot` as `protocore.runtime.query_engine` names it (the pin imports the name into `query_engine` and reads that global when the line runs, so a patch of `query_engine.migrate_snapshot` is what is called, one of `contracts.snapshot` is not, and a refusal is raised from the `await`, not from the call that made the coroutine), then `runtime/query_engine/resume.rs` on the bridge (`host_awaitable`), then the host's config takes the resumed `model_name` and calibration (`dataclasses.replace`, `rc.model_copy`).
- Slot `_provider_chain_advances` over `EngineState::provider_chain_advances`.

### `resume_from_snapshot` (`runtime/query_engine/resume.rs`)

The reference's order (`query_engine.py:3622-4263`): delivery binding, run identity, deadline clock, tree ledger, every parse (history, state, turn count, usage, anchor, continuity, step settings, compaction, interrupts, run cause), then the provider chain (`_restore_provider_chain_position` before `self.history = …`, `:3773-3776`), then the mutations. A refusal (`ResumeError::Refused` → `ValueError`) leaves the engine as it was. A stored `AWAITING` with no pending interrupt is `ResumeError::UnwitnessedAwait` → `UnwitnessedAwaitError`, raised as the pin raises it: after the history (persisted marker forgotten), state, turn count and interrupts were assigned (`:3775-3791`).

**What is read of the mapping** (`bind/resume/snapshot_input.rs`). Only the payload's own fields (`resume::is_snapshot_field`: the restored, identity, continuity, derived and unheld fields) are converted to JSON, at the coroutine's first step; any other key is ignored unread, as the reference ignores it, whatever it holds (`object()`, a value nested past any stack). An input budget, read from the environment at each resume, is spent before anything is copied for it, and a snapshot past it is refused with `ValueError` naming the field and the variable before anything changed (the engine's config included):

- before the schema migration, on the mapping as the host handed it: every top-level key counts as a value (the migration copies the mapping, so an unknown key is not read but is not free), and a payload of an older version is counted wherever the upcasters read it (the payload's fields and `run_work_ledger`, `subagent_tree_budget`, `pending_approval_tool_call_id`, `context_manager_pinned_tools`), since they rebuild the history;
- on the migrated payload, as it is converted.

Both are one loop over an explicit stack of open containers, never a recursion, and a container's length is held to what is left of the budget before any item of it is read; a refused snapshot costs no more memory than the budget allows (`test_resume_snapshot_budget_first.py` measures the peak resident set across refusals of 3 million unknown keys, a version-4 history of 100 000 messages, and a field holding a dict, a list and a lazy `Sequence` of millions of items: under 16 MiB each, against 93 to 547 MiB before). For the JSON types the count is exact; another container (`Mapping`, `Sequence`, `set`, dataclass) is counted by its `len()` and read through its own protocol.

| variable | default | why |
|---|---|---|
| `PROTOCORE_SNAPSHOT_MAX_DEPTH` | 256 levels, also the most it may be set to | a message's metadata and a tool call's arguments are held to `MAX_DATA_NESTING_DEPTH` (200) by their models, five levels below the payload, so an engine's own payload stays below 206; the conversion does not recurse, and the crate's own readers of the document (deserialisation, clone, drop) are held to 256 levels, measured on a host thread of 256 KiB of stack (`test_a_field_nested_to_the_limit_resumes_on_a_small_host_thread`) |
| `PROTOCORE_SNAPSHOT_MAX_VALUES` | 2^24 (16 777 216) values, keys included | a history of 3 000 messages is about 10^5 values; two orders of magnitude above |
| `PROTOCORE_SNAPSHOT_MAX_TEXT` | 2^28 characters of text and keys | at most 1 GiB as UTF-8, far above any context window; it bounds what one conversion copies |

The reference has no such budget; a value of a known field nested past 256 levels that the pin would read (a ``history`` past 200 levels is refused by `Message`'s own validator on both, and the `run_cause` by `RunCause`'s: the wheel raises that model's `ValidationError` as the pin does, whatever the depth - `snapshot_input::refused_by_model`; a `usage`, a `compaction` and the like keep the budget's `ValueError`) is a loud difference.

**A `Message` in `history`.** The pin restores `[Message.model_validate(m) for m in history]`: a `Message` (a subclass too) is taken as it is, a mapping is validated, anything else is the model's `ValidationError` (the first refused item, the engine untouched). `snapshot_document` reads `history` item by item (a list, a tuple, or any other sequence such as `engine.history` of another engine): an item that is a native `Message` is put in the history as its own allocation (`resume_from_snapshot_with`, `given`: `(index, message)`) and stands as `null` in the document, unread; its Python object is the history's object of it afterwards (`engine.history[i] is msg`, watched for in-place changes as an object put in with `engine.history = [...]`). Every such item costs one value of the input budget. A mapping that holds what JSON cannot (a `datetime`, bytes, a set) is validated by the facade's `Message.model_validate` and the message it makes goes the same way, with no object kept. A mapping of an older schema version is read as before. Test: `test_resume_message_history.py` (42 cases against the pin: identity, order, a subclass, big integers, a message edited after the resume, every refused kind of item, a failed resume leaving the engine); the golden `resume_snapshot` is unchanged.

**Counters.** The reference counts in Python integers, the engine in `i64`. Every number under `resume::COUNTER_FIELDS` (turn count, usage, compaction, the ledger, the longfile, precondition and nudge counters, the run's work ledger, the usage rows, the lanes, …) and every `int()` the resume reads, a decimal string included, is held to `resume::SNAPSHOT_NUMBER_LIMIT`, the I-JSON range `±(2**53 - 1)`: past it the resume is `ValueError("snapshot <field> is <value>, outside the range a native engine restores a counter from (...)")` before anything changed. Within it a counter can still grow by `2**63 - 2**53` steps and a sum of 1 024 of them stays an `i64`, so no step of a resumed run overflows (`overflow-checks` is on in release: an overflow would be a panic). The pin resumes every such value and counts on it; values past `2**53` are a loud difference. `crates/protocore-py/tests/test_resume_counter_range.py` resumes every counter at `-1`, `0`, `±(2**53-1)`, `2**53`, `2**63-1`, `2**63`, `2**64`, `-2**63-1`, `10**30` and `10**400` on both and counts on it (a ledger entry, a turn, a snapshot): within the range every answer is the pin's. What a `history` item holds as data (the `metadata` of a message or a block) is not a counter: an integer of any size there is carried (`types/model_bigint.rs`, `test_types_big_integers.py`); the snapshot's other fields keep the range.

**Indexes into lists.** A restored index is not checked against its list: the reference reads it where it is used, and so does the engine, with the same answer and the same step. `tool_precondition_index` indexes `config.tool_preconditions` as a tuple is indexed: `>= len` is no entry (nothing is forced), `-len..-1` reads from the end, and one before the start is `IndexError: tuple index out of range` at the next read of the current entry (the first request of the next turn, the admission of a tool result the caller brings, the `run_tool_preconditions` functions), after the history append and before the turn is counted, as the reference raises it. `retained_from_index` is clamped to `0` by the resume and sliced as `history[i:]`, `prompt_anchor.prefix_length` beyond the history drops the anchor, `provider_chain_advances` is walked relative to the chain, and a lane's `cursor` is carried; each answers as the pin does (`test_resume_index_cursor.py` runs all five at `-1`, `-100`, `-len`, `-len-1`, `0`, `len-1`, `len`, `len+1` and the range's top against the pin).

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
- `redispatch_external_calls` (2.0.0b1) — inside the engine's driving turn: every parked `external_call` interrupt, in the order parked, dispatched again past the gate (`dispatch_tool_preapproved`) under the parking walk (`RoundSink::new`); a call already answered in the history is released without running, one still away parks again under its own interrupt id and the run stays `AWAITING`, an emptied run is `RUNNING` with nothing driven. `_dispatch_tool_preapproved` and the generator itself are native functions of the query module (`bind/dispatch/engine_calls.rs`).
- `resume(engine, snapshot, ...)` — an async generator (`bind/resume/entry.py`, the shape the reference's is) over native steps; the resolution map and the approved-call drives it reaches are still `Unbuilt` (`resume_interrupts`, `resume_approved_tool`: they dispatch a preapproved call, which the dispatch area does not offer yet).

### The snapshot (`runtime/query_engine/snapshot.rs`)

`engine.snapshot()` (`query_engine.py:3164-3541`): the pin's flat mapping, key for key and in order (103 keys). Before it is built the run state is read in from the host's object (on a drive `pull_from_host`, from Python `native_handle`), so a ledger or tree budget the host put on `run_state` is what `run_scoped_state` states, and the ledger `ensure_run_work_ledger` mints is put on the host's object after. An allowance of the host's own type (not the native `RunWorkLedger` / `SubagentTreeBudget`) is refused (`SnapshotGap::ForeignAllowance`, `Unbuilt`). The queues are written from `EngineState::live_queues` (`list(self._steer_queue)`; an entry that is not a dict is refused, the pin would write a non-JSON object), `provider_chain_advances` from the state.

**The history travels shared.** `SnapshotSource::snapshot_shared` gives a `SharedSnapshot` (`ports/snapshot.rs`): every other field built, `history` a `null` placeholder at its place, the history held as `HistorySnapshot` beside the engine's `HistoryJsonCache`. The turn persists it as a `SnapshotEvent` (`EventStream::emit_snapshot`): the default implementation hands every stream the materialized `Event` (a host's, enterprise's: byte for byte what a whole snapshot gives); the native `InMemoryEventStream` keeps it as it came and dumps the history on the first read, outside its lock. Checks: `tests/resume_snapshot_shared.rs` (default stream, in-memory store, subscription replay = `emit(snapshot_with)`), the golden test compares `snapshot_shared(..).materialize()` with `snapshot()` on all 12 cases.

## Known differences

- `compaction.summarised_turn_ids` of `engine.snapshot()` is the pin's order (a `set` of the ids made in the order they were summarised, listed); in the `state_snapshot` event the turn persists itself, where no Python object is made, it is the order they were summarised, where the pin's follows the string hash (`PYTHONHASHSEED`); every reader uses membership only.
- A list assigned to the native engine's queue slots is the queue (`engine-surface.md`): `q.append(x)` after `engine._steer_queue = q` reaches the turn until the turn assigns the queue afresh. An entry that is neither a dict nor a `QueuedPrompt` is refused at the assignment (`TypeError`) rather than lost on the next read.
- `engine._queue_sync` read off the native engine is a new `QueueSync` with the engine's records; changing its lists in place does not reach the engine.
- `snapshot()` from Python outside a drive reads the chain's rung and the pool's unfinished commands off the host's objects (`HostReads`), as the reference does.
- A resume does not update the context manager's copy of the rc (`self.context_manager.update_rc`, the context-manager area's).
- `render_skills_catalog` reads `entry.name` / `entry.description` as strings; the reference would sort and format any objects.
- A snapshot counter past `±(2**53 - 1)` and a converted field past the input budget are refused (`ValueError`), above; the pin reads both.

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
| every counter at the edges of `i64`, against the pin; no panic | `tests/resume_counter_range.rs`, `crates/protocore-py/tests/test_resume_counter_range.py` |
| unknown fields unread, the input budget | `crates/protocore-py/tests/test_resume_snapshot_input.py`, `test_resume_snapshot_budget_first.py` |

## Files

Every file this area owns matches a pattern of `export/owners.d/resume.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/resume.toml`, `export/gate/native_exceptions.d/resume.toml`,
`export/gate/log_messages.d/resume.toml`, `export/gate/gate.d/resume.toml` and
`export/facade/native.d/resume.toml`.
