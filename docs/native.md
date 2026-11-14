# GIL-free native loop

The agent turn of the pinned upstream core (`export/UPSTREAM`) is being
translated into `crates/protocore`, with `import protocore` served by the
generated facade `python/protocore` over the extension `protocore._rs`.

- The design and its rules: [`native/design.md`](native/design.md).
- How files are translated: [`export.md`](export.md). What the wheel still
  owes `import protocore`: [`substitution.md`](substitution.md).
- Who owns which file: `export/owners.d/<area>.toml`, one fragment per area;
  the gate (`scripts/gate.sh`) checks it, and `export/scripts/check_owners.py --diff <base> --area <area>`
  shows whether a branch stays inside its area.

## Where the port stands

Measured by the upstream step of `scripts/gate.sh` on `main` `f3ead28` (wave 4,
partway) with the gate's own change, against the pin `5e0f073` (2.0.0a26): of
the 4 915 nodes of the upstream suite the wheel runs, **4 055 pass**, 793 are
`stub` (they reach a part that is not built and stop on a loud
`UnbuiltError`), 29 are `source_shape` (they read the pin's source text, each
named in `export/source_shape_exceptions.toml`) and 38 fail:
**13 excepted** (a native exception with a substitute test, whose `expect` is
in the failure) and **25 open** (nothing excuses them). At wave 3's end
(`e68ccca`) the figures were 3 735 / 1 128 / 29 / 23; the gate then forgave any
failure of a node that had touched a stand-in, so the open ones were hidden in
`stub` or in the 17 "excepted": since wave 4 it looks at what the failure says
([`native/gate.md`](native/gate.md)). The 139 must-run nodes pass. A wave moves
nodes from `stub` to `passed`; a node that passed does not go back.

| | native today | not native yet (stands behind a loud `UnbuiltError`) |
|---|---|---|
| data and values | contracts (core, stores), `types` (models, dataclasses), constants and `LoopConstants`, JSON helpers, token estimates, budgets, events, prompts and templates, snapshots and their migration | - |
| context | window, compaction and request building, the context manager and session compaction, wire format | the parts of `runtime/context` the turn's recovery calls (112 stand-ins) |
| tools and hooks | registry, retrieval, surface, deferral, the built-in and memory tools, hooks, safety, ingress, the in-memory adapters | `tool_dispatch` remainder (48) |
| providers | pure providers, the provider chain, the native OpenAI-compatible provider, adapters of host objects to the ports | - |
| the turn | the loop's skeleton (`runtime/query`): text turns and turns with tools, the stream with every kind of delta, dispatch, terminal handling, recovery after failures, compaction rounds; resume from a snapshot (`from_snapshot`, background, skills, live control) | what the turn still reaches in `runtime/query` (about 300 stand-ins at wave 3's end: mostly stream, dispatch, terminal and resume branches), `turn_policies` (24), `query_engine` (10), `loop_strategies`, `result_eviction`, `tool_image_retention`, `execution_profile`, `correctness_bind` |
| around the turn | `bench/` (turn, loop lag, snapshot, memory), the gate and its scanners, CI | the owner's benchmark targets are measured and reported, not met yet ([`native/gate.md`](native/gate.md#benchmarks-bench)) |

Per area, passed of the nodes its files hold at that run: dispatch 445 of
764, stream 450 of 571, terminal 203 of 351, resume 175 of 295, policies
220 of 255, integration 182 of 237, engine-surface 95 of 132; every other
area has no `stub` node (types 637, rc 427, tools 364, context-manager 213,
providers 153, hooks 123, window 58, snapshot 48, ...). A wave-4 area page
says what it moved.

What the drop-in owes `import protocore`, the compatibility lane for plain
Python collaborators and the ABI are in [`substitution.md`](substitution.md).

## Deviations from the pin that are accepted

A deviation is *accepted* when it cannot be removed without giving up what the
native turn exists for, or the owner decided it; every other difference from
the pin is a defect to close. The list below holds only loud ones: the
difference shows itself at the call that meets it (`UnbuiltError`,
`TypeError`, `ValueError`, a `CopiedContainerWarning` naming the attribute),
and each says why it is not removed. Differences that cannot be made loud
(an order, a thread, a type of a value) are not here: they are the owner's
list after it, "Observable differences that are not loud". Both are detailed
in the page of the area that has them under "Known differences".

1. **Visibility of engine state to concurrent code** (owner's decision,
   `mem-000612`; [`native/design.md`](native/design.md)). The native turn runs
   off the loop's thread whenever the task that consumes it is not inside a
   step of `turn.next()`, and from start to end on a history of
   `PROTOCORE_RT_INLINE_MAX_HISTORY` messages or more
   ([`native/bridge.md`](native/bridge.md), "Who polls a turn"); inside a step
   the consumer polls it on the loop's thread, and no other task of the loop
   runs meanwhile. It keeps each stretch the pin runs between two
   `await`s together: inputs under the engine lock, the ports called outside
   it, every write of the stretch under one more hold. A task on the host's
   loop sees the engine before a stretch or after it, never half of it; what it
   can see that the pin never shows is the state *before* the current stretch
   while the stretch executes (a history without the message being built, a
   counter not yet moved). Removing this needs the GIL for the whole turn.
   State has one home: the crate's engine state or a slot over it; there is no
   copy in `__dict__` to drift. A message of `engine.history` is one such
   place with two readers: Python changes what the message handed out in
   place, and the history takes the change in before native code reads the
   history again ([`native/engine-surface.md`](native/engine-surface.md), "A
   message changed in place": what is seen, what is not, what it costs).
   The look is accepted at a cost that follows what the host *holds*: a
   message whose handed-out containers nobody but itself holds is not
   looked at again, and every one the host keeps an alias of costs about
   0.3-0.8 us a look, on the loop's thread on either path of the turn. A
   host that reads every message's metadata and lets it go pays one full
   look (release wheel, `bench/turn_bench.py --only held`, load about 3:
   loop hold 0.6-0.9 ms at 3 000 messages, 0.5 ms at 10 000); a host that
   keeps an alias of every one pays it at each read of the turn (hold
   1.5-2.5 ms at 3 000, 6.7-6.9 ms at 10 000, over the 2 ms target). The list
   attributes are live sequences over the state (`engine._steer_queue.append(x)`
   reaches the engine; see 10 for a builtin list the host keeps); a value the
   native state cannot hold is refused with `UnbuiltError` naming the slot,
   not stored.
2. **`PartialRefusal`: the order of a native refusal** ([`native/stream.md`](native/stream.md)).
   A `TurnCallback` returns a `Result`: a host's `record_partial_attempt`
   that raises makes the policy that called it raise, at the call, as in the
   pin. The loop's own write of a failed attempt's partial
   (`partial(_persist_partial_attempt_to_history, ...)`) is refused with a
   `TurnError`, which the callback cannot carry: that refusal is kept and
   raised by the loop as soon as the consultation of the policy returns, and
   it wins over the policy's outcome. In the pin the exception leaves the
   policy at the call; here the policy finishes first, then the turn fails
   with the refusal. Nothing is lost silently.
3. **Replacing a part the native turn calls directly is refused, not ignored.**
   A method replaced on the instance or the class of an engine's
   `ContextManager` other than its compaction (`force_compaction`,
   `run_compaction`, `has_proactive_work` replaced, a tier of the manager's
   module replaced, `correctness_bind.fire_lifecycle` or
   `request_budget.estimate_request_prompt_tokens` replaced: the turn goes
   through the host's object, settled once when the turn opens, and never
   leaves the crate otherwise), a latch a host assigns after the engine took
   it: `UnbuiltError` at the assignment, or at the opening of the next turn.
   The engine's `needs_compaction` / `needs_emergency_compaction` set on the
   instance are called; `None` there is refused. A compaction pass through
   the host's manager in a run with a request manifest sink is refused (the
   summariser's requests would be the manager's to record).
   Tests that patch module functions the crate calls itself are *native
   exceptions* with a substitute test in the crate or the binding
   (`export/gate/native_exceptions.d/`, 30 nodes, ceiling 1 % of the suite);
   the gate holds each to the text it fails with. Open: the same refusal for the
   in-memory hook/blob/event adapters, and `needs_compaction = None`.
4. **Order and shape of calls into the host.** A native async iterator is not an
   async generator (`inspect.isasyncgen` is false; no `asend`/`athrow`). The
   branches of a `gather` are one host task per call, so `current_task()` differs
   between two calls of one branch, and the host sees the calls of different
   branches in a different order (`rec0 rec1 rec2 start0 start1 start2` where the
   pin shows `rec0 start0 rec1 start1 rec2 start2`). A store's arguments are read
   when its coroutine runs, not at the call, in the places the area pages name.
   A sync method of an object marked `protocore.native.thread_safe` is called
   on the thread that polls the turn, in a copy of the consumer's context: a
   worker of the runtime, or the loop's own thread when the consumer polls
   ([`native/compat.md`](native/compat.md)). Which of the two is not part of
   the contract; that the object may be called off the loop's thread is.
5. **Values the native types cannot hold.** Sets reach a tool's metadata as
   sorted JSON lists; the live sets are not `set` instances; `summarised_turn_ids`
   is listed sorted; `classified_reason` of the terminal error event is always a
   string; floats outside the finite set, a lone surrogate in a command, an
   integer beyond `i64` in a payload, a regular expression the `regex` crate
   cannot compile (it reads as one that could match, the call goes the serial
   way) behave as the area pages say. Snapshots: each difference from the pin is
   loud (`TypeError`, `OverflowError` or `SnapshotError`; see
   [`native/snapshot.md`](native/snapshot.md)).
6. **Rust's Unicode tables** for case folding and `\s`/IGNORECASE (U+001C..U+001F,
   U+0130/U+0131); the stemmers and tool-name ordering are checked against
   golden files recorded on the pin.
7. **A replaced tier of the context manager that returns is not carried.**
   The pass works on its own copy of the history, state and ledger. A module
   function the pin's tests replace (`run_tier1_truncation`, `run_floor`, ...)
   that *raises* is carried in full, as the pin takes a tier's error; one that
   *returns* ends the pass with `UnbuiltError` naming the function
   ([`native/context-manager.md`](native/context-manager.md)).

8. **A test that reads the source of `query._dispatch_tool`.**
   `test_query_parallel_subagents.py::test_delegation_slot_release_is_centralized_in_dispatch_tool`
   reads `inspect.getsource(query._dispatch_tool)`; the native `_dispatch_tool`
   is a builtin with no Python source, so `inspect` raises `TypeError` and the
   node stays a native exception (`export/gate/native_exceptions.d/dispatch.toml`).
   The property itself - a serial delegation's tree slot is released and taken
   again only in the dispatch of one call, the fan-out's own wait being the only
   other place - is asserted over the crate's sources by
   `crates/protocore/tests/dispatch_source_shape.rs::the_delegation_slot_is_released_and_taken_again_only_where_the_reference_does`
   (the substitute of the node's entry in `export/source_shape_exceptions.toml`),
   and behaviourally by `dispatch_delegation.rs::the_permit_gives_its_slot_back_across_the_join_and_takes_it_again`.

9. **The pin's inventory tests that read the engine's Python source.**
   `test_snapshot_state_inventory.py` (four nodes) walks
   `inspect.getsource(QueryEngine.snapshot)`, of `resume_from_snapshot` and of
   `_restore_provider_chain_position`; `test_rearm_state_inventory.py`
   (`test_every_constructor_attribute_is_classified`,
   `test_every_attached_attribute_is_classified`) walks `__init__` and the
   package. They check that every attribute a re-arm preserves is carried by
   the snapshot and assigned back, or named process-local, and that every
   constructor or attached attribute is classified for a re-arm. The native
   methods are builtins with no Python source, so `inspect` raises
   `TypeError`; a Python wrapper whose text lists attributes it does not read
   would make the nodes pass without checking anything, so it is not
   written. The same property is held natively against the pin's own lists,
   recorded from the pinned checkout into
   `export/gate/golden/engine_inventory.json`
   (`golden_cases/engine_inventory.py --check` in the gate):
   `crates/protocore/tests/resume_engine_inventory.rs` (the snapshot side,
   both ways: a preserved attribute of the pin classified nowhere natively,
   or a native classification or snapshot key the pin does not have, fails)
   and `crates/protocore/tests/engine_surface_rearm_inventory.rs` (the
   re-arm side, an exhaustive pattern over the engine's state, and every
   attribute of the pin's `_RESET_ON_REARM` mapped by name to its native
   home, both ways). The six nodes are native exceptions held to the
   `TypeError` they fail with.

10. **What an engine's typed state shares with the host's objects**
   ([`native/engine-surface.md`](native/engine-surface.md), "Live lists").
   The engine keeps its continuity as typed values; the objects the host is
   handed stand for them without a second copy where the object is one of
   the facade's own classes - the `CompactCheckpoint` assigned or read (one
   `SharedCheckpoint`, its `file_op_facts` a live list), a `UsageRow`,
   `Lane`, `Span` or `IntentRecord` a list holds, the list attributes until
   another list is assigned. What is accepted:
   - a `dict` or `list` *inside* a value the engine holds - a row of
     `profile_audit`, `Span.attributes`, `IntentRecord.reserved_result_ids`,
     `_last_request_manifest` - reads as a read-only copy, and a change in
     place raises `UnbuiltError` naming it; a changed copy assigned is
     written. (The turn replaces the manifest with every request, so no view
     of it could be the pin's dict either.)
   - a builtin `list` or `dict` handed to the engine (`engine.profile_audit =
     rows`, any list attribute given a builtin list, a builtin dict put into
     `profile_audit`, the dict assigned to `_last_request_manifest`) is copied
     into the typed state, and the copy is announced: the assignment raises a
     `protocore._rs.CopiedContainerWarning` naming the attribute. On the pin
     the attribute would be that very object, so `rows.append(x)` afterwards
     would be the engine's; here it is not. Why not removed: keeping the
     host's object as the attribute means a second, untyped copy of the state
     the turn reads, synced on every read of the turn (a builtin container
     cannot be watched for a change), which is what the native state exists
     to avoid. What the engine hands out - its live lists, the read-only
     copies of its rows - is taken back without a warning. The pin's own code
     assigns fresh lists and appends fresh rows, and is not warned about.
     Still silent: the `file_op_facts` list of a `CompactCheckpoint` the host
     made and kept before assigning the checkpoint (a field of a model, not
     an attribute of the engine).
   - an `IntentRecord` another engine's `open_intents` holds is refused
     (`UnbuiltError`) instead of being shared: each engine's turn changes
     its records natively, and two typed copies would part.
   - a list the turn itself replaces (the usage ledger's append, the
     live-control queue operations) keeps the sequence handed out; only an
     assignment by the host and a resume let go of it as the pin's old list.
   - `RuleFile`, `CommandGrant` and the paths are frozen values, read as new
     objects of the state's values each time (`engine.discovered_rules[0] is
     engine.discovered_rules[0]` is false).

11. **Smaller differences of the dispatch and the retrieval** (owner's
    decisions):
    - The per-tool soft cap counts under the run state's native lock instead
      of awaiting the host's `cap_state.lock`; where the pin would mint a fresh
      `asyncio.Lock`, `cap_state.lock` stays `None`. Counts are serialised
      either way; a dispatch that starts while another has counted and not
      written back keeps that count, and a run state the dispatch cannot read
      in or write back fails the dispatch
      ([`native/dispatch.md`](native/dispatch.md)).
    - `InMemoryBlobStore._store` and `InMemoryEventStream._streams` are
      read-only mappings over the native adapters; a write raises
      `TypeError` instead of reaching the store.
    - A replaced `AnalyzedCatalogue` / `ToolIndex` the registry builds through
      is handed the documents in name order, not in registration order
      ([`native/tools.md`](native/tools.md)).
12. **Work a turn leaves running, after the turn's end**
    ([`native/bridge.md`](native/bridge.md), "Work a turn leaves running").
    While the turn lives, the branches a fail-fast `gather` leaves and the
    task `shield` keeps are polled with the turn and interleave with it at
    their awaits only. After the end they run on a worker of the runtime,
    beside the next turn of the same engine: each stretch of either is
    atomic under the engine's locks, but two stretches no longer alternate
    only at awaits, as tasks of one loop do. What such work changes is what
    the branch of a batch changes (the dispatch's records of its own call,
    its hooks, the host's tools); keeping it on the loop's thread would need
    a poller of the loop for work nobody awaits. A sync method of a port such
    work calls after the consumer took the end runs as a job of the loop's
    queue - a callback of the loop, so `asyncio.current_task()` is `None`
    there - in the branch's context; before the end it already runs in the
    consumer's task, not the branch's, so the task is not the pin's either
    way. A Rust host's drive keeps no work: it is a task of the runtime from
    the start, and outside a runtime it is lost loudly (ERROR, a panic in a
    debug build). This one is not loud: it is listed here because it is the
    owner's decision and shapes how the wheel is used, and again in the list
    below.
13. **`next_` of an around handler awaited from another task.** The pin runs
    the wrapped call in the task that awaits `next_`; here the turn's
    consumer is inside the handler and cannot make the call for another
    task. Such an await - `asyncio.create_task(next_(ctx))` in an async
    handler, `asyncio.ensure_future(next_(ctx))` returned by a sync one -
    raises `UnbuiltError` at its first step instead of waiting for ever
    ([`native/bridge.md`](native/bridge.md), "A call of the host that waits
    for the turn").

Removed since wave 5, so as not to be looked for here: a `ToolDispatcher`
the host puts at `engine._tool_dispatcher` is the one the turn dispatches
through ([`native/dispatch.md`](native/dispatch.md)); a replaced reactive
compaction pass is called with the pin's keywords only (`reactive=True`, no
`protect_tail_from_index`, `record_request` or `llm_tiers`);
`correctness_bind.fire_lifecycle` on an engine that is not the wheel's reads
it as the pin does; `build_llm_request(messages=[dict])` validates the dicts
into messages; a Python provider is handed the request over the turn's own
value, its messages the objects `engine.history` has for them.

### Observable differences that are not loud (the owner's list)

These cannot be turned into an error at the call that meets them, because
nothing the host calls is refused: what differs is an order, a thread, a
type or a moment. Each is the owner's to accept or to order removed.

- **Concurrency** (1, 12): a task of the loop can see the engine's state
  before the current native stretch while the stretch runs; work a turn
  leaves running goes on, after the turn's end, on a worker beside the next
  turn of the same engine.
- **Order and threads of host calls** (4): branches of a `gather` reach the
  host in a different interleaving; `current_task()` differs between two
  calls of one branch; a `thread_safe` object's sync method may run on a
  worker.
- **Value types** (5, 6): sets reach a tool's metadata as sorted lists; the
  live sets are not `set` instances; Rust's Unicode tables for case folding
  and `\s`.
- **Policy consultations driven by the host** (`_CORE_TURN_POLICIES.apply`, a
  native policy's `apply`): the flags and the outcome are written back onto
  the host's `TurnContext` when the consultation's drive ends - at its end,
  or when a consumer that closed the generator early (`aclose`, `break`) had
  it cancelled - not as each policy goes. A consumer that stops after an
  event the drive has already gone past gets the state the drive reached,
  which can be further than the pin's step.
- **The user message a turn admits** is a new object in `engine.history` and
  in the provider's request, not the object passed to `run()`; a change the
  provider makes to it in place reaches neither.
- **A `CompactCheckpoint`'s `file_op_facts`** list kept by the host before
  the checkpoint was assigned (10).

Not deviations but still open, so as not to be read as accepted: the owner's
benchmark targets (turn <= 5 ms at any history length, a callback holds the
loop <= 2 ms, a repeated snapshot <= 5 ms, RSS within +-10 % after 20 runs) are
reported by the gate on every run and not met yet; `test_stream_liveness`
passes when the consumer polls the turn and is still a failure to close on
the runtime's path (the idle timer of the next stream against a virtual
clock); `EffortRequest` and the
background-wake pool are `stub`.

## Where each area stands

Each area keeps its own page and edits no other; this index does not change
when an area does.

- [`integration`](native/integration.md) — the integrator: shared files (workspace manifests, every mod.rs that is not an area's package, lib.rs, #[pymodule]), the turn's Rust skeleton (runtime/query, runtime/query_engine), the source map, the legacy tree.
- [`ports`](native/ports.md) — ports and execution: crates/protocore/src/{ports,exec}/**, the lock discipline.
- [`contracts-core`](native/contracts-core.md) — data contracts of the core in Rust (25 modules); their Python objects are the types area's.
- [`contracts-stores`](native/contracts-stores.md) — data contracts of the stores in Rust (9 modules); their Python objects are the types area's.
- [`leaves`](native/leaves.md) — leaf modules: constants, events, runtime/events, budgets, chain parser, dispatch outcome.
- [`rc`](native/rc.md) — LoopConstants, config, JSON helpers, token estimates, the RC generators.
- [`bridge`](native/bridge.md) — the bridge: the binding's runtime (rt/**), the log bridge, protocore.native.
- [`prompts`](native/prompts.md) — prompts and templates (MiniJinja).
- [`facade`](native/facade.md) — the facade generator (frozen), the facade's shims and data, the stand-in, the extension's namespaces.
- [`gate`](native/gate.md) — the gate: scripts/gate.sh, the runner and its plugin, scanners, the reference environment, docs index.
- [`types`](native/types.md) — the binding's types: model base, Pydantic emulation, catalog, dataclass emulation, the Python objects of the contracts.
- [`snapshot`](native/snapshot.md) — snapshots and their migration.
- [`tools`](native/tools.md) — tool registry, retrieval, surface, deferral and the built-in tools.
- [`context`](native/context.md) — compaction, request building, wire format.
- [`window`](native/window.md) — the history window: caching, trimming, splitting, persistence.
- [`context-manager`](native/context-manager.md) — the context manager and session compaction.
- [`hooks`](native/hooks.md) — hooks, safety, ingress.
- [`providers`](native/providers.md) — pure providers, provider chain, in-memory test adapters.
- [`compat`](native/compat.md) — adapters of host objects to the ports.
- [`native-provider`](native/native-provider.md) — the native OpenAI-compatible provider.
- [`policies`](native/policies.md) — turn policies and the loop strategies around them.
- [`engine-surface`](native/engine-surface.md) — QueryEngine as a Python object and its surface.
- [`stream`](native/stream.md) — streaming, recovery, resilience.
- [`dispatch`](native/dispatch.md) — tool dispatch, permissions, preconditions, terminal handling.
- [`resume`](native/resume.md) — resume, background work, skills, live control.

## Bisecting the history

Some commits of the translation do not build: a series of three or four commits
changes a type before its users follow, and the commit that fixes the series
builds again. `docs/bisect-skip.txt` lists them, one SHA per line, with a
comment (`#`) above each series that names the commit where the tree builds
again. Skip them all at the start of a bisect:

```sh
git bisect start <bad> <good>
git bisect skip $(grep -v '^#' docs/bisect-skip.txt)
```

The list was made with `cargo check --workspace --all-targets` on each commit,
and holds while the history keeps its SHAs: a rewrite of the range makes it
obsolete. A commit added to the range that does not build goes into the file
with the commit that fixes it.
