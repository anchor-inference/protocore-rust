# Native port: area `bridge`

The bridge: the binding's runtime (rt/**), the log bridge, protocore.native.

Written by this area only (`export/owners.d/bridge.toml`); the shared index is
[`docs/native.md`](../native.md).

## What the bridge does

A native turn runs on a tokio worker and never runs Python. Everything the
reference does inline in the body of a turn — yield an event, await a tool, a
hook, a policy, a store, call a sync method of a port — the turn asks of the
task that consumes it, and that task runs it itself, on the loop's thread:

```text
worker (turn)                         loop thread (consumer task)
  drive.emit / inline / spawn_host      await turn.next()        <- TurnNext
     push Request -> drive queue             step(): pop Request
     push Wake    -> loop queue              Event  -> StopIteration(event)
     write(2) one byte (no GIL)              Inline -> make the call, step its
  wait (oneshot + watchdog)                            coroutine, yield its futures
                                             Spawn  -> loop.create_task(...)
  _pump (add_reader): drain, disarm,         Done   -> StopAsyncIteration / raise
  run jobs: Log, Wake, Run
```

So `asyncio.current_task()` in a tool or hook is the consumer's task,
contextvars it sets are seen by the consumer after `__anext__`, and a
`task.cancel()` of the consumer lands in the host coroutine's own await
(its `finally` runs before the turn's next step). When the consumer waits on
the native turn itself, a cancel is one request on the drive's
`exec::cancel::CancelSignal`: the turn's next cancellable await fails, the
turn emits nothing more and runs only its `finally` part, and the consumer
gets the very `CancelledError` it was cancelled with (a second cancel during
the `finally` part interrupts what is running and skips what follows, with
`__context__` set to the first).

Files (`crates/protocore-py/src/`):

| file | what |
|---|---|
| `rt/runtime.rs` | the one multi-thread runtime, built at the first turn; `PROTOCORE_TOKIO_WORKERS` (default `min(4, CPUs)`) — a property of the process, not a runtime constant; pid check + `os.register_at_fork(after_in_child=_reset_runtime)`, the parent's runtime is forgotten, never dropped |
| `rt/loop_queue.rs` | one queue per asyncio loop (`WeakKeyDictionary`): lock-free jobs, an `eventfd(2)` on Linux (a socket pair elsewhere, or where none can be made) watched by `loop.add_reader`, one `write(2)` per batch; `call_soon_threadsafe` fallback when `add_reader` is missing (forced by `PROTOCORE_RT_WAKEUP=threadsafe` with the feature `rt-wakeup-fallback`); `weakref.finalize` marks a queue gone |
| `rt/drive.rs` | `DriveShared` — the binding's `ports::DriveScope` (`emit` lockstep, `cancel`, `host()` = the drive itself, for the compat adapters to downcast); requests (`Event`, `Inline`, `Spawn`, `Done`); `inline`, `spawn_host` (both `HostCall`), `inline_blocking` (a sync port method: the worker blocks in `block_in_place`); `TurnBody` and `launch` (under `TurnScope::run`, `catch_unwind`, the log scope) |
| `rt/host_call.rs` | `HostCall<T>`: a `Future` + `exec::cancel::Interruptible` with output `Result<T, PortError>`; `interrupt` = `CancelledError` into the inline coroutine (on the future it waits on) or `task.cancel()` on a host task; watchdog |
| `rt/turn_stream.rs`, `rt/turn_next.rs` | the consumer's side: `TurnStream.next()` / `.close()`, the trampoline step, `TurnNext` with `send`/`throw`/`close` |
| `rt/host_awaitable.rs` | a native coroutine (`await x` = its value) over the same trampoline |
| `rt/host_error.rs` | `HostError` (`Port`, `LoopClosed`, `Closed`, `LockOrder`); `PortError` <-> Python exception: the host's object travels as `Raised::origin` and is raised again as itself |
| `rt/py_clock.rs` | `PyClock: exec::clock::Clock` (`time.monotonic`/`time.time` through the trampoline) and `PyLoopTimer: Timer` (`loop.time()`, `loop.call_at`) |
| `rt/gil.rs` | `py_enter` (panics under a native lock) and `py_try_enter` (`HostError::LockOrder`); counts GIL entries on runtime threads (feature `count-gil`) |
| `rt/counters.rs` | the process counters the gate reads per node, `protocore._rs.runtime_info()`: `drives_native` (turns the native engine executed: its turn body calls `counters::note_native_turn` as the turn starts), `drives_total` (every turn driven at all: each drive `launch` starts, whatever its body, and each Python turn of the facade, which calls `protocore._rs.note_python_drive()`; the bridge's own test turn counts only here), `inline_host_calls` (`inline`, `inline_blocking` through the queue), `branch_host_tasks` (`spawn_host`, and the inline calls of a branch of `gather`), `sync_direct_calls` (`inline_blocking` off the runtime), `py_enter_on_workers` (with `count-gil`) |
| `rt/sync_cell.rs` | `SyncCell<T>`: `&mut`-only cell, lets a pyclass keep one-shot callbacks |
| `rt/callable.rs` | `HostFn`: a Python callable as native code calls it (sync: the returned value as it is; `call_async`: awaited when awaitable) - through the trampoline on a worker, right on the worker for a `thread_safe` callable, on the calling thread off the runtime; a primitive without a `CallCx` finds its drive by `current_drive()` (a task-local set by `launch`). Builders of the crate's primitives: `run_fn`, `maybe_str_fn`, `state_change_emitter`, `nullary`; `event_source` (a host async generator function as an `EventSource`: one `__anext__` per event, `aclose` when the sink closes, an unchanged event reaches the consumer as the host's own object); `native_events` (a native body over an `EventSink` as a Python async iterator, a `TurnStream`); `no_ports`, `turn_event_from_py` |
| `rt/spin.rs` | the spin each side of a drive's handshake makes before it sleeps (see below) |
| `rt/testing.rs` | `_TestTurn` / `_TestState`: a scripted turn without an engine (feature `rt-testing`) |
| `log_bridge.rs` | `tracing` -> `logging`: thresholds without the GIL, records in queue order before the next event, nothing delivered under a native lock |

`python/protocore/native/`: `run_generator` (what `engine.run` returns: a real
async generator, `finally: await turn.close()`), `run_coroutine`,
`runtime_info`, `HostLoopClosed`, `DriveClosed`; `drive` and `thread_safe`
are `_Unbuilt` stand-ins until `protocore._rs.native` publishes them.

Everything is published in `protocore._rs.native`, except the counters
(`protocore._rs.runtime_info()`).

Features of `protocore-py`, none of them in a release wheel: `rt-testing`
(the scripted turn), `count-gil` (the GIL counter: `worker_gil_entries`,
`py_enter_on_workers` appear only with it), `rt-wakeup-fallback`
(`PROTOCORE_RT_WAKEUP=threadsafe`); `gate` turns on all three, and the gate
builds its wheel with it. A loop without `add_reader` falls back to
`call_soon_threadsafe` in every build: without it such a loop could not
drive a turn at all. A wheel without `rt-testing` skips the bridge's tests
(`conftest.py`).

## The handshake: spin, then sleep

An event is a lockstep handshake: the turn pushes it and waits for the
consumer's answer, the consumer takes it, runs its `async for` body, asks
for the next one and waits for the turn's next request. Both waits used to
end in a sleep and a wake-up (the worker parked until the relay woke it;
the loop slept in `epoll` until the turn's `write(2)`), about 25-50 us per
event on a loaded machine. Each side now first spins on what it waits for
(`rt/spin.rs`): the worker on the answer, the consumer's step on the next
request. A request pushed while the consumer spins wakes no loop
(`consumer_spinning`, a `SeqCst` flag/fence pair with the push).

* budget `PROTOCORE_RT_SPIN_US` (microseconds, default 50, `0` = off), a
  property of the process like the number of workers, read at the first
  spin; `runtime_info()` reports `spin_us`, `spin_hits`, `spin_misses`;
* the spin gives the CPU up (`yield_now`) every 64 iterations: with more
  runnable threads than cores the other side may be waiting for this CPU;
* a spin that runs out of budget turns spinning off for the next 8 waits of
  that side of that drive;
* the consumer's spin holds the GIL and the loop; one step of the
  consumer's task goes on through spins for at most 500 us
  (`MAX_STEP_THROUGH_SPINS`) and then sleeps on the turn, so the loop runs
  its other callbacks.

Nothing of the handshake changed: no event is made before the consumer asks
for it, `stop()` from the consumer's own task is a flag the turn reads at
its next check, from another task a cancel. Real batching (the turn running
ahead into a buffer) was not done: the turn would act on a stop flag one or
more events late and its state would be ahead of what the consumer saw - a
silent difference from the pin.

Before it takes a request, a step runs what the turn queued for the loop
(its log records, its `on_loop` jobs): the turn can push both while the
consumer's task is still in the step that started it or answered an event,
and that step would otherwise take the request before the wake-up that
runs the jobs (records after the event, `_current_turn_task` set late).

## Shutdown

A thread of the runtime that asks for the GIL once the interpreter
finalizes is ended by CPython inside `take_gil` (`pthread_exit`); its Rust
frames unwind with the thread counted as holding the GIL, so what they drop
is freed without it (a segfault at exit) or the forced unwind aborts. The
binding registers `protocore.native._shutdown` with `atexit` (it runs after
the host's own hooks): from then on a runtime thread does not attach
(`py_try_enter` answers `LoopClosed`, `py_enter` parks the thread until the
process ends), and the hook waits, with the GIL released, up to 1 s for the
threads already on their way. `Python::try_attach` covers a finalization
that did not run `atexit`.

## exc_info

A `tracing` field `exc_info` holding `&dyn Error` becomes `record.exc_info`
of the Python record: the host's exception with its traceback for a
`PortError` the host raised, an exception of the first importable class of
the chain for a native `PortError` or an `LlmError`; another error type is
kept as `exc_text` only.

## Checks

`crates/protocore-py/tests/test_rt_*.py` on the installed wheel (41 tests):
cancel on a native await (0 events after, closing snapshot written, same
`CancelledError`), cancel of an inline coroutine (its `finally` before the
next step), swallowed cancel (turn goes on), `current_task()` and
contextvars, host task (context copied, cancelled and awaited), second
cancel during the closing snapshot, `aclose`, a dropped generator, no
prefetch, cancel in the consumer's body; exceptions as the same object,
`BaseException`, panic, `timeout_task` (cancel and wait, swallowed value
kept), native coroutine, patched `time.monotonic`, loop timer; 10 000 events
in order, two loops in two threads, the threadsafe fallback (by a loop
without `add_reader` and forced), a closed loop -> `HostLoopClosed` without a
hang; runtime built at the first turn, `PROTOCORE_TOKIO_WORKERS` (default,
bad value), fork; 1 000 turns x 4 engines with a host policy reading and
writing the native state, a `logging.Handler` reading the state; no GIL on
runtime threads during a native turn; no callback holds the loop for more
than 2 ms during a turn of 10 000 events (the hold leaves out the time the
kernel kept the loop's thread off the CPU, from `/proc/thread-self/schedstat`,
so another process's load does not count; best of three turns).

`crates/protocore-py/tests/test_bridge_*.py`: the callable adapter and the
generators both ways (`test_bridge_callable.py`), records and jobs before
the next request with a step made to wait for the turn every time
(`_settle_before_pop`, `test_bridge_order.py`), the spin
(`test_bridge_spin.py`), shutdown with runtime threads asking for the GIL
in an `atexit` hook and with the threadsafe wake-up (`test_bridge_shutdown.py`,
subprocesses), `exc_info` outside and inside a turn (`test_bridge_logs.py`),
the wait of a foreign verdict (`test_bridge_host_error.py`), the native
monotonic clock on `time.monotonic()`'s base: the run start a turn stamps
and a start the host stamped long ago against the deadline
(`test_bridge_clock.py`; `SystemClock::monotonic` reads
`clock_gettime(CLOCK_MONOTONIC)`, as CPython does).

## Known differences

* `classified_reason` of the terminal `error` event is always a string
  (`ClassifiedFields.reason: Option<String>` in the crate); the pin keeps
  the verdict's own type (`getattr(reason, "value", reason)`, 429 stays an
  int). Agreed fix after the turn's skeleton lands: the field becomes a
  JSON value (contracts-core, integration, bridge).

## Where it stopped

- The binding crate has `test = false` (an extension module cannot link a
  test harness), so the bridge is tested from Python only.
- `drive(engine, msg)` and the engine's wrappers are the engine-surface
  area's; `thread_safe` and the port adapters are the compat area's.
- Branches of `gather`: `exec::join` polls each branch as code of a branch of
  its own (`current_branch()`), and an inline call into the host starts at its
  first poll. Started by a branch, it is a task of the host made on the loop's
  thread (a job of the loop queue, not a request of the consumer), in the
  branch's context - a copy of the consumer task's context taken at the
  branch's first call and kept for its later calls - so the branches of a
  batch wait on the host side by side, and a timeout cancels the task. One
  task per call, not one trampoline task per branch: `current_task()` differs
  between two calls of one branch, and a nested branch copies the consumer's
  context, not its parent branch's. A sync call of a branch still runs in the
  consumer's task.
- The order in which the host sees the calls of the branches differs too.
  When each branch makes two calls in a row (tier 2 of compaction with a
  `record_request`: the record, then `complete_text`), the pin's `gather` runs
  a branch's two calls in one step of its task: `rec0 start0 rec1 start1 rec2
  start2`. Here a branch's next call is started when the native code has
  seen the end of the previous one, on the next round of polling the
  branches, so all the first calls of a round start in one step of the loop
  and the second calls in a later one: `rec0 rec1 rec2 start0 start1 start2`.
  Each branch still makes its own calls in its own order, in its own
  context, and as many branches wait on the host at once. The pin's order is
  not kept on purpose: it would take the native code deciding a branch's next
  call inside the step of the loop that ends the previous one, so either the
  loop's thread waits there for a worker (a hold of the loop each call) or
  the other branches' first calls wait until each branch has started its
  next one (the branches one after another, which the batch width and the
  shared deadline of the summariser rule out).
- The loop's thread never wakes a task of the runtime itself (`rt/handoff.rs`):
  an answer, an acknowledged event or the start of a turn is stored lock-free
  and the wake goes to one relay thread of the process (`protocore-wake`,
  started at import and again in a child of `fork()`), which schedules the
  task. A child of `fork()` takes the relay over afresh: the parent's queued
  wakes (tasks of a runtime whose threads the child does not have) are
  forgotten and the relay is disarmed, so a fork between a queued wake and
  the relay taking it does not leave the child's relay asleep for good. A remote schedule takes the scheduler's mutexes, and a worker
  preempted while holding one kept the loop asleep for milliseconds under
  load. What still stops the loop's thread under load is the kernel's page
  migration (memory compaction: a page fault in `migration_entry_wait`), not
  a lock of the process.
- The loop's time (`PyLoopTimer::now`), `time.monotonic()`/`time.time()`
  (`PyClock`) and the copy of the consumer's context for `thread_safe`
  objects are read as jobs of the loop queue (`DriveShared::on_loop_blocking`),
  never behind a host coroutine the consumer is stepping: a deadline is armed
  while the call it bounds hangs.
