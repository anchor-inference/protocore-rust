# Native port: area `ports`

Ports and execution: `crates/protocore/src/{ports,exec}/**`, the lock discipline.

Written by this area only (`export/owners.d/ports.toml`); the shared index is
[`docs/native.md`](../native.md).

The area has no upstream test file of its own (`export/gate/subsets.d/ports.toml`
is empty): it answers with its Rust tests, and the bridge and the turn build on
it. The contracts below are what they build on; a change to them is additive
only and is announced to their owners.

## Execution (`exec/`)

| Module | What it is | Reference behaviour it keeps |
|---|---|---|
| `lock.rs` | `LevelLock` (levels `Engine` < `Turn` < `Cell`), `locks_held()` | the only place a native lock is taken (`clippy.toml`, `check_lock_lint.py`); a lock at or below a held level panics; the value is reached in a sync closure |
| `cancel.rs` | `CancelSignal`, `Cancelled`, `cancellable`, `Interruptible`, `cancellable_task`, `Native`, `Settled`, `shield`, `Detach` | `Task.cancel()`: one request, consumed by the first cancellable await the drive *stands on*; an operation that completes without suspending completes and leaves the request pending; once an await has suspended, a request found on resumption wins over a value that arrived meanwhile (asyncio's `_must_cancel`) — a finished host task is then not interrupted, its outcome is dropped |
| `timeout.rs` | `timeout`, `timeout_task` → `Timed`, `Elapsed` | `wait_for`/`timeout` of 3.12: cancel, **wait**, then `TimeoutError`; a value returned after swallowing the cancellation is the result; zero delay does not start a native operation; an outer cancellation is not turned into a timeout |
| `join.rs` | `gather`, `gather_fail_fast`, `GatherError`, `BranchOutcome` | branches polled in the awaiting task (no `tokio::spawn`), results in branch order; `return_exceptions=True` waits for all; fail-fast returns the first failure *in time* and hands the rest to `Detach` uncancelled; a cancellation interrupts every running branch and waits for all |
| `emitter.rs` | `channel() -> (Emitter, EventPull)`, `Closed` | `yield` of an async generator: `emit` resolves when the consumer asks for the **next** event; no buffer, no prefetch; `close()` (aclose) fails the waiting and every later `emit` with `Closed` |
| `stack.rs` | `deep`, `grow`, `TOO_DEEP`, `RED_ZONE`, `ROOM`, `SEGMENT`, `HOST_WALK_MAX_DEPTH` | the reference's walks over model and caller data run on the interpreter's heap-allocated frames and end in `RecursionError`; a native walk would end in `SIGSEGV` at a depth that depends on the build and the thread (see "Stack depth" below) |
| `clock.rs` | `Clock` (`monotonic`, `time`), `Timer` (`now`, `sleep_until`), `SystemClock`, `TokioTimer`, `ManualTimer`, `sleep` | `time.monotonic/time.time` and `loop.time/loop.call_at`, replaceable by the host (the bridge provides `PyClock` / `PyLoopTimer`) |

Two ways to cancel an await:

* **native future** — `cancellable(sig, f)`: on a request `f` is dropped (a
  synchronous cancel-and-wait) and the await is `Err(Cancelled)`;
* **operation with its own teardown** (a host task, a timeout over one, a
  `PortFuture`) — `cancellable_task(sig, t)`: `t.interrupt()` is called for
  each request and `t` is awaited to its end. `Err(Cancelled)` when it ended
  cancelled; `Ok(outcome)` when it ended otherwise (a value although
  cancelled, or another error raised while winding down). A cancellation that
  the host delivered straight into its coroutine (the trampoline path, no
  `request()`) comes back as `Ok(Err(PortError::Cancelled(_)))`; the turn
  treats `PortError::Cancelled` as `Cancelled`.

Awaits the reference does not let a cancellation interrupt *again* (the
closing snapshot, drains) are ordinary cancellable awaits: the first request
is already consumed, a new one is delivered, as a second `cancel()` interrupts
a `finally` in Python. `shield` is `asyncio.shield(ensure_future(...))`.

## Ports (`ports/`)

| Module | Pinned Protocols |
|---|---|
| `mod.rs` | `PortError` / `Raised` / `HostValue`, `PortFuture`, `native`, `ready`, `Ports` (the 14 constructor ports of `QueryEngine` + `turn_policies`) |
| `drive.rs` | `DriveScope`, `CallCx`, `PortsRef`, `DriveId`, `TurnScope`, `NativeDrive`, `CancelEventPort`, `IEventStream`, `PortStream` (async iterator: `next`, `aclose`) |
| `llm.rs` | `ILLMProvider` (+ `IRequestTokenCounter`, `IVisionCapability` as capabilities), `IProviderChain`, `Summariser`, `StreamItem`, `UniformStream` |
| `tools.rs` | `Tool`, `IToolRegistry`, `IToolRetriever`, `IToolSafetyPolicy`, `IToolOutcomeStore`, `IDelegationTool`, `IToolTransport` |
| `hooks.rs` | `IHookManager`, `ILifecycleRegistry`, `AroundNext` (`Fn`, may be called repeatedly), `LifecycleHandler`, `AroundHandler`, `Disposer` |
| `policy.rs` | `ITurnPolicy`, `ITurnState`, `AgentLoop`, `IResilienceClassifier`, `CacheObserverProtocol`, `IRequestManifestSink`, `IReasoningEffortClassifier`, `ITurnContextProvider` |
| `stores.rs` | `ISkillStore`, `IBlobStore`, `IRunStore`, `IRunToolErrorCounter`, `ISessionStore`, `ITodoStorage`, `ISearchIndex`, `IMemory`/`IProvenanceMemory`, `IMemoryWritePolicy`, `IMemoryContentScanner`, `IWorkspace`, `IAgentDispatch`, `RuntimeConstantsProvider`/`ICoreConstantsProvider` |
| `background.rs` | `IBackgroundTaskPool`, `IWorkPool`, `WorkHandle`, `StartWork`, `TerminalObserver` |
| `prompts.rs` | `IPromptTemplateProvider` |
| `mcp.rs` | `McpTransport` |
| `engine_view.rs` | `EngineView` (public members of `QueryEngine` read by `soft_stop`, `tool_deferral`, `session_compaction`, `run_tool_preconditions`, `forced_terminal`, `loop_strategies`) and `EngineSlots` (each module's private attributes on the engine as the module's own state type) |
| `contract.rs` | the data types the signatures name, re-exported from their modules (below) |

Additive members since the first translation (each with a default, so an
implementor that predates them still compiles):

* `Tool` (`ports/tools.rs`) reads the attributes the tool round partitions
  and times calls by, each with the value a tool that lacks the attribute
  reads as: `is_concurrent_safe` (`false`), `is_destructive` (`false`),
  `should_defer` (`false`), `default_timeout_ms` (`None`, a JSON value the
  dispatcher coerces), `side_effect_class` (`None`) and `as_delegation`
  (`None`, else the tool as an `Arc<dyn DelegationTool>`). Their pinned
  readers are `_is_parallel_safe_tool`, `_resolve_tool_timeout_seconds` and
  `_tool_is_delegation` / `_delegation_tool`.
* `contracts::run_state::RunStateHostSync` (`pull` / `push`, taking the
  `CallCx`) is reached through `RunScopedState::pull_from_host` /
  `push_to_host`: see [contracts-core](contracts-core.md).
* `SystemClock::monotonic` on unix reads `clock_gettime(CLOCK_MONOTONIC)`,
  the clock `time.monotonic()` reads, so a reading the host stamps on a run
  (`_run_started_monotonic = time.monotonic() - 60`) and one the turn takes
  are on one base; the wall-clock deadline of a native turn is measured on
  it. Off unix it still counts seconds from the first reading in the process,
  which is not the host's base (the bridge works on unix only).

Each method's doc names the pinned `file:line` it mirrors. Not ported as
ports, on purpose: `IConstantsRegistry` (a registry of the constants area,
not called by the turn), `ISpendAdmission`, `TextToolCallGrammar` (internal
to the providers), `ClassifiedLike`, `RefusalLike` (shapes, not
collaborators), `BackgroundTaskView` (a trait of `contracts::background`,
contracts-stores' area).

### The rules every port keeps

1. **Witness.** Every method takes `cx: &CallCx`; the returned future does not
   borrow it. The engine's state is reached through a closure that borrows the
   drive's `CallCx` mutably (`EngineSlots::with(&mut cx, …)`, the engine's
   `with_state`), so a port call under a native lock does not compile.
   `CallCx` is not `Clone`; a branch gets one through `fork()`.
2. **Sync stays sync, async stays async**, as the pin declares the method:
   `render`, `get`/`list_*`/`compute_effective_surface`, `count_tokens`,
   `evaluate`, `classify_error_text`, `record_run_cache_hit_rate` are sync and
   are called between the snapshot of a stretch and its commit, never under a
   lock; `TurnPolicy::{name, coordinates}` are read once when the turn
   assembles its policies; `stream_with_tools`, stores and `IEventStream.emit`
   are async. A sync method of a host object may block the calling worker
   until the host's loop has run it in the consumer's task (the trampoline);
   it is never called on the loop's thread.
3. **Async methods return `PortFuture`** (`Pin<Box<dyn Interruptible<Output =
   Result<T, PortError>> + Send>>`), awaited through `cancellable_task`,
   `timeout_task` or `join`; dropping one unfinished elsewhere is a
   programming error (the binding asserts it in debug builds).
4. **Ports are read at the point of the call**: `cx.ports().llm` loads the
   engine's `ArcSwap<Ports>` now; `engine.llm = …` mid-turn is seen by the
   next call.
5. **Exceptions keep their identity**: `PortError::{Cancelled, Exception,
   Base}(Raised)` — the class chain (mro qualnames), the message and the
   original object (`HostValue`). `except Exception` matches `Exception`
   only; `Cancelled` and `Base` (`KeyboardInterrupt`, `SystemExit`) pass
   through it. The binding's `HostError` converts to and from it.
6. **Provider streams** (`query.py:13639-13665`): the future of
   `stream_with_tools` covers a host returning a coroutine; `UniformStream`
   fixes the kind by the first item and drops items of the other kind.

### Data types of the signatures

`ports/contract.rs` re-exports every contract type a signature names from
the module that ports it: `contracts::{types, llm, hooks, middleware, tools,
tool_registry, tool_retrieval, evidence, tool_outcome, turn_policy,
resilience, observability, reasoning_effort, turn_context, run_state,
interrupt, memory, workspace, background, search, skills, runtime_constants}`
and `runtime::{events::envelope::TurnEvent, loop_state::LoopState}`. Two are
aliases, as in the pin: `SubagentHandle = Arc<dyn WorkHandle>` and
`TaskView = Arc<dyn BackgroundTaskView + Send + Sync>` (what the task pool's
`list` / `get` hand out). Constants travel as `SharedLoopConstants`
(`Arc<LoopConstants>`; the snapshot is not `Clone`). The engine's history
travels as `HistorySnapshot` (`ports/history.rs`, re-exported by
`ports/engine_view.rs`): a persistent list of `Arc<Message>`, a 32-way trie of
full leaves plus a tail, as a Clojure vector. `EngineView::history`,
`TurnState::history` / `set_history`, `TurnState::append_history` and
`replace_history` take and give it. A read is three reference counts; an append
(`push` on a read, then `set_history`, or `append_history`) makes a new version in
amortized constant time and copies no message; every other clone keeps the
version it had. On the pin `h = engine.history; engine.history.append(x)` lets `h`
see `x`; here `h` keeps the list it read, so the turn reads again after each write
and each `await`. `tests/ports_history_share.rs` checks the sharing; with
`--release --ignored --nocapture` it measures, over 1 000 / 4 000 messages: a read
7 / 7 ns for `Arc<[Message]>` and 10 / 10 ns for this list (a copied `Vec` 1.2 /
5.1 ms); a run of appends from nothing through the port's read-append-write
260 ms / 4.1 s for `Arc<[Message]>` (every append copies every message),
3.7 / 51 ms for `Arc<[Arc<Message>]>` (every append copies every pointer) and
0.6 / 2.1 ms for this list (`Vec::push` in place: 1.0 / 4.3 ms).

A fact that is a fold over the messages in order is kept with the list
(`HistoryFact`, `HistorySnapshot::fact`): every clone of a history and every
list made by appending to one share the kept states, and a fact asked of a
list that extends the version it was folded over takes only the messages
appended since. A list that was rebuilt, cut or changed in the middle shares
nothing with the kept version from the first message that differs, and is
folded again from the start; either way the state is the fold over the whole
list. The fold takes no parameters, so a predicate that has some (a tool's
name, a floor) reads its answer from an index the state keeps. Whether one
version extends another is `shared_prefix_len`: the leading messages both hold
as the same `Arc`s, read from the trie (a node both hold is skipped whole), so
after an append it walks one path and the two tails. `iter_shared` walks the
shared messages leaf by leaf. `tests/ports_history_facts.rs` holds a fact to
the fold by a pass on lists appended to, cloned and appended on both sides,
rebuilt, cut, with a message replaced or removed and a prefix compacted away,
asked in any order, and shows that after an append one message is taken.

Four types whose modules are not ported yet are still named stand-ins (a
JSON value under the type's own name; `STAND_INS` lists them with their
pinned module): `ToolPermissionDecision`, `QueryEngineConfig`, `TokenUsage`,
`ContextBundle`. Bringing one in is replacing its `stand_in!` line with
`pub use`; no trait changes.

## Stack depth

Every recursive walk over data whose depth the data chooses takes a guard of
`exec::stack`:

* `deep(|| ...)` for a walk that calls nothing but Rust (a JSON value, a
  parsed literal, a snapshot document, a schema): below `RED_ZONE` (768 KiB in a release build, 1.5 MiB in a debug one)
  of stack left the body moves to a 4 MiB heap segment (`stacker`), so the
  walk reaches any depth on any thread. Under Miri it runs in place.
* `grow(|| ...)` for a walk that may enter the host (a Python object, a
  template value backed by one): the same with `ROOM` (128 KiB) in place of
  `RED_ZONE`, so a host thread started with a small `threading.stack_size()`
  (64 KiB, a musl thread's default 128 KiB) walks as deep as the main thread.
  Such a walk stops by depth, never by the stack: in the binding each level
  runs through `rt::depth::level`, which is also `Py_EnterRecursiveCall`, so
  the walk stops with `RecursionError` where `json.dumps`, `repr` or `==` of
  the reference would, and a value that holds itself ends there too. CPython
  3.14 counts C recursion by the stack pointer and leaves its check alone on
  a segment (`_Py_MakeRecCheck` looks only just under the thread's own soft
  limit), so there the levels are also counted against
  `sys.getrecursionlimit()`. The crate's own host walks (a template value as
  JSON or `repr`) stop at `HOST_WALK_MAX_DEPTH` (10 000).

A turn whose consumer launches it on a thread with less than `RED_ZONE` of
stack left is not polled by the consumer: it runs on a worker of the runtime
(`rt::turn_task::stack_for_inline`), whose stack the crate's library walks
(serde_json's clones, comparisons and drops) are measured against.
`engine.snapshot()` assembles its payload under `deep` (the reads that may
reach the host come first, on the caller's stack) and converts it to Python
objects in a loop over an explicit stack (`rt::snapshot_py`), as it converts
every JSON value and event payload it hands the host. The entry points with
the largest frames of a debug build (`QueryEngine.__init__`, the
configuration's conversion) run under `grow` too. Measured on the snapshot
test of `test_resume_snapshot_budget_first.py` (a field 256 levels deep,
resume, `snapshot()`, drop), the smallest host thread that runs it: release
57 KiB, debug 65 KiB, the reference 58 KiB, whatever the depth.

The explicit limits of the reference stay where they are, with their errors
(`MAX_DATA_NESTING_DEPTH` for metadata and tool arguments, the parsers'
`JSONNestingDepthExceeded`, the decoder's `RecursionError` past
`NATIVE_NESTING_LIMIT`). What the libraries under the walks do (serde_json's
and minijinja's clones, comparisons and drops recurse) is bounded by what
the ingresses let in: JSON text stops at serde_json's 128 levels, a Python
object at `MAX_DATA_NESTING_DEPTH` (a template variable deeper than that
stays the host's object), and a `json_utils::Value` copies, compares and
drops level by level. `tests/ports_stack_depth.rs` runs each walk with a
100 000-deep document on a 256 KiB thread and what each ingress admits on a
2 MiB one (a tokio worker's), in every build, and scans the three crates for
a self-recursive function that takes no guard.

## Lock discipline

* `LevelLock` (above) and `clippy.toml` deny every other lock.
* `crates/protocore/tests/lock_discipline.rs` scans `crates/protocore/src`:
  inside a closure given to `with` / `try_with` / `with_state` /
  `with_unwitnessed` there is no `.await`, no `cx`, no `.ports()` / `.emit()`
  / `.scope()` / `.host()`, no `py_enter`; WARN-or-above log records there
  must be listed in `BUFFERED_LOGS` (none today). It proves itself on
  fixtures of each breach.

## Tests

`cargo test -p protocore --test exec_cancel --test exec_timeout --test exec_join
--test exec_emitter --test ports_contracts --test lock_discipline --test
ports_stack_depth`, plus the
unit tests of `exec::lock` and `exec::clock`. Shared doubles:
`crates/protocore/tests/ports/fake.rs` (a pretend host task that lets a
cancellation through, swallows it or fails in its teardown; manual polling).

## Where it stops

* Four stand-ins of `contract.rs` wait for their modules:
  `runtime::tool_permission`, `runtime::query_engine` (`QueryEngineConfig`),
  `runtime::usage`, `runtime::context::manager`.
* `EngineView` has no `context_manager` yet: it joins the view with the
  context manager's native type.
* The binding's side of every contract — the trampoline behind
  `DriveScope::host`, `PyClock` / `PyLoopTimer`, `HostError` ↔ `PortError`,
  the debug assertion on a dropped host call, the log buffer under a lock —
  is the bridge's.

## Files

Every file this area owns matches a pattern of `export/owners.d/ports.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/ports.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/ports.toml`, `export/gate/log_messages.d/ports.toml`,
`export/gate/gate.d/ports.toml` (its checks) and `export/facade/native.d/ports.toml` (the
names the extension builds for its modules).
