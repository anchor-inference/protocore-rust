# Native port: area `leaves`

Leaf modules: constants, events, runtime/events, budgets, chain parser, dispatch outcome.

Written by this area only (`export/owners.d/leaves.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Every module of the area is at the pin, in the crate and in the extension: no
stand-in is left in them (`export/facade/native.d/leaves.toml` names all 50),
and the area's upstream subset (`export/gate/subsets.d/leaves.toml`, 4 files,
49 nodes) passes on the wheel (`scripts/unit_gate.sh leaves`: DONE).

| Module of the pin | Crate | Extension (`bind/leaves/`) |
|---|---|---|
| `constants` | `constants.rs`: all 19 constants, plus the name tables the binding publishes | `constants.rs` |
| `runtime/error_kinds` | `runtime/error_kinds.rs` | `constants.rs` |
| `events` | `events.rs`: `EventName` (71), `TOOL_TRANSPORT_EVENT_FIELD`, `Subscriptions`, `EventBus<H>` (table under a `LevelLock`, snapshot, removal by id, `publish` for native `EventHandler`s) | `events.rs`: `EventBus` (native coroutine `publish`), `_logger` |
| `runtime/events/{types,envelope,memory}` | `EventType` (55), `TurnEvent` (+ `durable_payload`), `InMemoryTurnEventBuffer<E>` | `TurnEvent` on the model base (`frozen_py_model!`), `to_event`, `_utcnow_ms`, `InMemoryTurnEventBuffer` |
| `runtime/loop_state` | transitions, `assert_awaiting_is_witnessed`, `UnwitnessedAwait` | the three functions; `TERMINAL_STATES`, `_VALID_TRANSITIONS` built lazily |
| `runtime/chain_parser` | unchanged since a3; `str.strip` whitespace now as Python's | `parse_chain`, `CommandSegment`, `_TWO_CHAR_OPS`, `_ONE_CHAR_OPS` |
| `runtime/tool_arguments` | over `ToolRoleMap` and `serde_json::Value` | over the native `ToolRoleMap` or any object with `aliases` |
| `runtime/run_work_budget` | `RunWorkLedger`, `ChildRunGrant`, `as_count`, `mint_run_work_ledger` | `RunWorkLedger` (shared `Arc<LevelLock<_>>`), `ChildRunGrant`, `_as_count`, `mint_run_work_ledger` |
| `runtime/subagent_budget` | `SubagentTreeBudget` (asyncio 3.12 semaphore restated without a loop: hand-off FIFO, cancellation after a grant passes the slot on, `Waker`-based), `AcquireSlot`, `SubagentTreePermit` | `SubagentTreeBudget` (`acquire`/`_acquire_slot` native coroutines, `_semaphore` view, `_in_use`), `SubagentTreePermit` |
| `runtime/tool_dispatch` (outcome types) | `tool_dispatch/outcome.rs`: `DispatchErrorKind` | — (the facade module is the dispatch area's) |

How the pieces are built:

- **Enumerations and exceptions** stay the facade's Python classes (copied from
  the pin). Native code reads their members from the facade module when it
  runs; a value made of members (`TERMINAL_STATES`, `_VALID_TRANSITIONS`) is
  published through the namespace's module `__getattr__`
  (`bind/leaves.rs::publish_lazy`), which the facade's import reaches after
  the class is defined.
- **Coroutines** a host awaits (`EventBus.publish`, `SubagentTreeBudget.acquire`,
  the permit's three methods) are `bind/leaves/coro.rs::NativeCoroutine`:
  `send`/`throw`/`close`/`__await__`, registered as a
  `collections.abc.Coroutine`, inert until first sent to. A wait suspends on a
  loop future the crate's `Waker` completes: directly on the loop's thread,
  through `call_soon_threadsafe` from another one.
- **Locks.** The bus table, the ledger and the semaphore state are
  `LevelLock`s at `Level::Cell` (leaf locks: nothing is taken under them).
  Nothing under them calls Python or a port; wakers are woken after the lock
  is released, and the bus's table holds `Arc<Py<_>>` so a snapshot copies no
  interpreter reference count under the lock.
- **Dataclasses.** `CommandSegment` and `ChildRunGrant` are native frozen
  classes with the dataclass `repr`, equality, hashing, `__match_args__` and
  `FrozenInstanceError`.

Checks of the area:

- `crates/protocore/tests/golden_budgets.rs` replays
  `export/gate/golden/budgets.jsonl` (12 scripts recorded on the pin by
  `export/gate/golden_cases/budgets.py`, including an event loop driving the
  tree budget) on the crate; `gate.d/leaves.toml` runs the recorder's `--check`.
- `crates/protocore-py/tests/test_leaves_modules.py` asks every module of the
  area the questions the pin's own module (loaded from the pinned checkout)
  answers: constants, all 49 state pairs, a command corpus, tool-argument
  spellings, ledger scripts, tree-budget schedules on a loop, the bus's fan-out
  and its warnings, the envelope.
- Rust unit tests in each module.

## Where it stops

- `DispatchOutcome` (crate) holds `ToolCall`, evidence records and result
  images of `contracts.types` / `contracts.evidence` / `contracts.tools`
  (contracts-core); it lands with them. Its facade module is the dispatch area's.
- `TurnEvent.to_event` builds the facade's `protocore.contracts.types.Event`,
  a stand-in until contracts-core builds it; the crate's envelope has the
  durable payload and name, not the record.
- `TurnEvent.payload` is a host field: the Python object as given (Pydantic
  copies the mapping on validation); a native turn that emits envelopes passes
  its payload as an object too.
- `BlockVisibility` (re-exported by `runtime/events/types`) is contracts-core's.
- `CommandSegment` and `ChildRunGrant` are not seen by `dataclasses.fields` /
  `replace` / `asdict` (the dataclass emulation is the types area's).
- An `EventBus` name that is not a string is refused (`TypeError`); the
  reference files any hashable key.
- Counts past `i64` (a ledger cap, `_as_count` of a huge int) saturate; the
  reference keeps Python's unbounded integers.
- `SubagentTreeBudget` is not bound to the first event loop that uses it (the
  reference's semaphore refuses a second loop).
- `json_utils` is the rc area's (`export/owners.d/rc.toml`), not this one.
- The a3 files `legacy-a3/src/runtime/{events/*,run_work_budget,subagent_budget}.rs`
  are superseded by this area's modules; `legacy-a3/**` is the integration
  area's to remove.

## Files

Every file this area owns matches a pattern of `export/owners.d/leaves.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/leaves.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/leaves.toml`, `export/gate/log_messages.d/leaves.toml`,
`export/gate/gate.d/leaves.toml` (its checks) and `export/facade/native.d/leaves.toml` (the
names the extension builds for its modules).
