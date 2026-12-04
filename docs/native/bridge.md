# Native port: area `bridge`

The bridge: the binding's runtime (rt/**), the log bridge, protocore.native.

Written by this area only (`export/owners.d/bridge.toml`); the shared index is
[`docs/native.md`](../native.md).

## What the bridge does

A native turn never runs Python on a thread of the runtime. Everything the
reference does inline in the body of a turn — yield an event, await a tool, a
hook, a policy, a store, call a sync method of a port — the turn asks of the
task that consumes it, and that task runs it itself, on the loop's thread.

The turn is one future, and who polls it depends on where the consumer is
(`rt/turn_task.rs`, "Who polls a turn" below). While the consumer's task is
inside `await turn.next()` it polls the turn itself, on the loop's thread:

```text
loop thread (consumer task), one step of await turn.next()
  answer the previous event            <- the turn's emit returns
  loop:
    run the loop queue's jobs (Log, Run)
    pop Request:  Event  -> StopIteration(event)
                  Inline -> make the call, step its coroutine, yield its futures
                  Spawn  -> loop.create_task(...)
                  Done   -> StopAsyncIteration / raise
    none: poll the turn's future right here (drive.emit / inline push a
          Request; a sync method of a port is a plain call)
```

The rest of the time - and for the whole of a turn on a long history - a
task of the runtime polls it, and the two sides talk across threads:

```text
worker (turn)                         loop thread (consumer task)
  drive.emit / inline / spawn_host      await turn.next()        <- TurnNext
     push Request -> drive queue             step(): pop Request (as above)
     push Wake    -> loop queue
     write(2) one byte (no GIL)
  wait (oneshot + watchdog)
                                        _pump (add_reader): drain, disarm,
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
| `rt/loop_queue.rs` | one queue per asyncio loop (`WeakKeyDictionary`): lock-free jobs, an `eventfd(2)` on Linux (a socket pair elsewhere, or where none can be made) watched by `loop.add_reader`, one `write(2)` per batch; on Windows a loopback TCP pair, which the proactor loop watches with a receive of its proactor kept pending; `call_soon_threadsafe` fallback when `add_reader` is missing (forced by `PROTOCORE_RT_WAKEUP=threadsafe` with the feature `rt-wakeup-fallback`); `weakref.finalize` marks a queue gone |
| `rt/drive.rs` | `DriveShared` — the binding's `ports::DriveScope` (`emit` lockstep, `cancel`, `host()` = the drive itself, for the compat adapters to downcast); requests (`Event`, `Inline`, `Spawn`, `Done`); `inline`, `spawn_host` (both `HostCall`), `inline_blocking` (a sync port method, always run on the loop's thread in the consumer's task: a plain call when the consumer polls the turn, a request the worker waits for in `block_in_place` when a worker does); `TurnBody` (`history_len` decides who polls) and `launch` (under `TurnScope::run`, `catch_unwind`, the log scope) |
| `rt/turn_task.rs` | `TurnTask`: the turn's future, polled by the consumer in its step (`poll_inline`) and by the runner on the runtime the rest of the time; one waker for both; `PROTOCORE_RT_INLINE_MAX_HISTORY` |
| `rt/snapshot_py.rs` | `engine.snapshot()` as Python objects: each message's dump is made Python objects once and kept in a slot of the engine beside its message (`MessageViews`, by `Arc` identity, forgotten by `rearm`); a snapshot is a copy with every dict and list new, only strings and numbers shared, so nothing done to one snapshot shows in another or in what is kept |
| `rt/profile.rs` | feature `rt-profile`: stopwatches on both sides of a drive, `protocore._rs.native._profile()` |
| `rt/host_call.rs` | `HostCall<T>`: a `Future` + `exec::cancel::Interruptible` with output `Result<T, PortError>`; `interrupt` = `CancelledError` into the inline coroutine (on the future it waits on) or `task.cancel()` on a host task; watchdog |
| `rt/turn_stream.rs`, `rt/turn_next.rs` | the consumer's side: `TurnStream.next()` / `.close()`, the trampoline step, `TurnNext` with `send`/`throw`/`close` |
| `rt/host_awaitable.rs` | a native coroutine (`await x` = its value) over the same trampoline |
| `rt/host_error.rs` | `HostError` (`Port`, `LoopClosed`, `Closed`, `LockOrder`); `PortError` <-> Python exception: the host's object travels as `Raised::origin` and is raised again as itself |
| `rt/py_clock.rs` | `PyClock: exec::clock::Clock` (`time.monotonic`/`time.time` through the trampoline) and `PyLoopTimer: Timer` (`loop.time()`, `loop.call_at`) |
| `rt/gil.rs` | `py_enter` (panics under a native lock) and `py_try_enter` (`HostError::LockOrder`); counts GIL entries on runtime threads (feature `count-gil`) |
| `rt/counters.rs` | the process counters the gate reads per node, `protocore._rs.runtime_info()`: `drives_native` (turns the native engine executed: its turn body calls `counters::note_native_turn` as the turn starts), `drives_total` (every turn driven at all: each drive `launch` starts, whatever its body, and each Python turn of the facade, which calls `protocore._rs.note_python_drive()`; the bridge's own test turn counts only here), `inline_host_calls` (the calls the consuming task runs itself: `inline`, and `inline_blocking` through the queue or made right in the consumer's poll), `branch_host_tasks` (`spawn_host`, and the inline calls of a branch of `gather`), `sync_direct_calls` (`inline_blocking` on a host thread that polls no turn), `py_enter_on_workers` (with `count-gil`) |
| `rt/sync_cell.rs` | `SyncCell<T>`: `&mut`-only cell, lets a pyclass keep one-shot callbacks |
| `rt/callable.rs` | `HostFn`: a Python callable as native code calls it (sync: the returned value as it is; `call_async`: awaited when awaitable) - through the trampoline on a worker, right on the worker for a `thread_safe` callable, on the calling thread off the runtime; a primitive without a `CallCx` finds its drive by `current_drive()` (a task-local set by `launch`). Builders of the crate's primitives: `run_fn`, `maybe_str_fn`, `state_change_emitter`, `nullary`; `event_source` (a host async generator function as an `EventSource`: one `__anext__` per event, `aclose` when the sink closes, an unchanged event reaches the consumer as the host's own object); `native_events` (a native body over an `EventSink` as a Python async iterator, a `TurnStream`); `no_ports`, `turn_event_from_py` |
| `rt/spin.rs` | the spin each side of a drive's handshake makes before it sleeps (see below) |
| `rt/testing.rs` | `_TestTurn` / `_TestState`: a scripted turn without an engine (feature `rt-testing`) |
| `log_bridge.rs` | `tracing` -> `logging`: thresholds without the GIL, records in queue order before the next event, nothing delivered under a native lock; a native thread never takes the GIL for a record (a bounded queue a thread with the GIL empties); records of linked crates (`hyper`, `reqwest`, ...) are not bridged |

`python/protocore/native/`: `run_generator` (what `engine.run` returns: a real
async generator, `finally: await turn.close()`), `run_coroutine`,
`runtime_info`, `HostLoopClosed`, `DriveClosed` and `thread_safe`, as
`protocore._rs.native` publishes them.

Everything is published in `protocore._rs.native`, except the counters
(`protocore._rs.runtime_info()`).

Features of `protocore-py`, none of them in a release wheel: `rt-testing`
(the scripted turn), `count-gil` (the GIL counter: `worker_gil_entries`,
`py_enter_on_workers` appear only with it), `rt-wakeup-fallback`
(`PROTOCORE_RT_WAKEUP=threadsafe`); `gate` turns on all three, and the gate
builds its wheel with it. `rt-profile` (not in `gate`) times the spans of a
drive: the turn's own work between two requests, its waits for the
consumer, the consumer's steps, the host's code; `_profile()` returns
`{"spans": {name: (count, total_ns, longest_ns)}, "long_work": [(request,
ns)]}` and `_profile_reset()` clears it. A loop without `add_reader` falls back to
`call_soon_threadsafe` in every build: without it such a loop could not
drive a turn at all. A wheel without `rt-testing` skips the bridge's tests
(`conftest.py`).

## Who polls a turn

In the reference the body of `QueryEngine.run` runs in the task that
iterates it. The native turn is a future, and the task that consumes it
polls that future itself for as long as it is inside a step of
`turn.next()`: it holds the loop's thread and the GIL there anyway. An
event is then the value of the very step that polled, a sync method of a
port is a plain call, an async one the same trampoline as before, and no
other thread takes part: a turn of 200 deltas makes no context switch.

Whenever the consumer is not in a step, the turn belongs to its runner, one
task of the runtime made the first time it is needed:

* the consumer took an event and runs its own code;
* it is suspended on a future of the host that a coroutine it steps waits
  on (a tool that sleeps);
* it sleeps on the turn (a native timer, a native stream, the host tasks of
  a batch of tools);
* it closed the stream, or dropped it.

A wake that reaches the turn then (a timer, the end of a host task, an
answer) is polled on a worker, which asks the consumer through the requests
and wakes the loop - the protocol every turn used before the consumer could
poll. That is why the branches of a `gather` go on while the consumer waits
in a tool, a tool's timeout fires while the tool hangs, and a turn nobody
consumes still runs its `finally` part. One waker serves both sides
(`TurnTask`): a wake marks the turn notified and wakes the runner when the
runner owns it; the consumer in a step sees the mark before it leaves. Only
one side polls at a time, and a wake during a poll makes the owner poll
again.

What does not change: the lockstep (the turn stops at its `emit` until the
consumer asks for the next event, nothing is made ahead), `asyncio
.current_task()` and the context of everything the host runs, cancellation
(`throw` into the stepped coroutine, or the drive's `CancelSignal`),
`stop()`, close and drop, and that no thread of the runtime takes the GIL.

**The step's budget.** A step of the consumer's task goes on polling for
at most 500 us (`MAX_STEP_THROUGH_SPINS`, counted from the task's last
resumption, the consumer's own code between two events included). Past it
the step yields a future the loop resolves in its next iteration
(`loop.call_soon`), so the loop's other tasks run, and the consumer comes
back and polls on; the turn stays its own and no thread is woken.

**Long histories stay on the runtime.** A poll cannot be interrupted, so
the consumer holds the loop for the budget plus the longest stretch of
native work between two requests of the turn. Such a stretch grows with
the history the turn reads. A turn whose history, after admission, holds
`PROTOCORE_RT_INLINE_MAX_HISTORY` messages or more (default 3072; `0`:
every turn) is therefore never polled by the consumer: its runner polls it
from the first poll to the last, as before, with the spin below.

The default is set by measurement, not learnt at run time, so a run can be
repeated. On the release wheel (`bench/turn_bench.py`'s `LoopHold`, a text
turn of 200 deltas on a fresh engine, 15 turns each, median and worst) the
longest hold of the loop by a turn its consumer polls was:

| history | 1 000 | 2 000 | 3 000 | 4 000 | 5 000 | 6 000 | 10 000 | 30 000 |
|---|---|---|---|---|---|---|---|---|
| hold, ms | 0.51 / 0.59 | 0.88 / 1.13 | 1.14 / 1.55 | 1.20 / 1.92 | 1.78 / 2.01 | 2.16 / 2.60 | 2.94 / 3.88 | 11.1 / 17.2 |

That is the step's budget plus a stretch of about 0.25 us a message: the
first fold of the facts kept with a history (`ports::history::HistoryFact`,
once for a list) and the request's view, which holds a pointer to every
message. The target is 2 ms; 3072 keeps the worst sample a quarter under
it. The limit was 4096 before the measurement: at 4 000 messages the worst
sample was within 5 % of the target. A turn the runtime polls holds the
loop for the step's budget only (0.4-0.5 ms at any length). When the
stretch stops growing with the history the limit can go. The limit
is a property of the process, read once, like the spin and the number of
workers; `runtime_info()` reports `inline_max_history`, `inline_turns`
(turns the consumer polled), `remote_turns` (turns of the runtime alone),
`inline_polls` and `runner_polls`. A body without a history (a hook
dispatch, a compaction tier, the scripted turn) is always the consumer's.
The path is chosen once, at launch, by the length after admission: a turn
whose history grows past the limit in its own tool rounds stays its
consumer's to the end. A value of the variable that is not a whole number
(`off`, `-1`) reads as the default.

The limit bounds the native stretch, not the look at the messages the host
may have changed in place ([`engine-surface.md`](engine-surface.md), "A
message changed in place"): a look is one callback on the loop's thread on
either path, and costs about 0.3-0.8 us for every message whose handed-out
containers the host still holds.

**Work a turn leaves running.** Where the reference leaves a task of the
loop behind - the branches of `asyncio.gather(*calls)` once one of them
raised, the task inside `asyncio.shield(ensure_future(...))` when its await
is cancelled - native code hands the future to its drive
(`DriveScope::detach`, through `CallCx::keeper()`). The binding's drive
keeps it with the turn's future (`rt/drive.rs`, `Whole`): whoever polls the
turn polls the work, the turn first, never both at once. So while the turn
lives what the turn and the work change is interleaved at their awaits
only, as the tasks of one loop are, and a run can be repeated; nothing is
spawned for it. The future ends when the turn and all such work have.
After the turn's end the work is polled on a worker of the runtime, beside
whatever the loop runs next - the next turn of the same engine included:
both reach the engine's state under its locks, but a stretch of one is not
kept whole against the other (an accepted deviation, `docs/native.md`). A
Rust host's drive (`NativeDrive`) keeps no work of its own: the default
`DriveScope::detach` makes it a task of the runtime the turn is polled on,
beside the turn from the start, and outside a runtime the work is lost with
an ERROR record (a panic in a debug build), never silently.

* The work is a task of its own (`Branch::task`): a call it awaits is a
  task of the host in its own context, a copy of the consumer's.
* The consumer's cancellation is not for it (`exec::cancel::OnItsOwn`, which
  the drive's keeper wraps every such work in): a cancellable await inside
  it never takes a request of the drive's signal, so the request stays the
  turn's. A signal of the work's own - the one a timeout inside it delivers
  through, as `asyncio.wait_for` in a task `shield` keeps cancels what it
  times - is taken as anywhere.
* The turn's end is handed to the consumer as soon as the turn has it; the
  work is not waited for.
* Once the consumer took the end (`DriveShared::release`), nobody steps the
  drive. A request made from then on - a sync method of a port, a call
  made outside a branch, a host task - is answered by the loop itself, as
  a job of its queue: the call is made in the context of the branch that
  asks (a fresh copy of the consumer's when it is no branch's) and what it
  returns to be awaited becomes a task of the host there. An event has
  nobody to go to and is refused (`Closed`).
* The loop cancels those tasks when it shuts down, as it cancels the tasks
  of the reference; the work gets the `CancelledError` as the outcome of
  its call. A call made after the loop went away fails with
  `HostLoopClosed` within the watchdog.
* A panic in such work ends that work alone, with an ERROR record.

Before the end is taken, a sync call of such work goes the way every sync
call of a branch goes: through the consumer's step, in the consumer's
context.

`test_rt_left_running.py`: the three kinds of call after the turn's end,
the turn's `finally` part beside a branch, the consumer's cancellation
left to the turn, a shielded call that survives it, contexts, a refused
event, a host error, the loop's shutdown and a loop that went away - and a
batch of two reads of the engine's own turn, one of which fails the turn
while the other goes on to its `post_tool_use` hook; and a child run
retiring its own background work under the shield (`stop_session` is a
task of its own, the run waits for it, and a cancelled run leaves it
running to its end).

**A call of the host that waits for the turn.** The consumer steps one
call of the host at a time and takes the drive's next request when that
call returned. An around-handler awaited by the turn awaits its `next_`,
and the turn answers `next_` by calling the wrapped tool: a call asked of
a consumer that is still stepping the handler. In the reference this is one
task, the tool's call nested in the handler's await.

`next_(ctx)` is a native awaitable with a drive of its own. When the first
step of such an awaitable runs inside the step of a call of the host
another drive's consumer is making (the same task, by construction:
`turn_stream.rs`, `STEPPED`), the outer drive lends its consumer
(`DriveShared::lend`): until that call returns, or the awaitable ends, is
closed or dropped, the calls the outer drive asks of its consumer
(`Inline`, `Spawn`) go to the innermost such awaitable and are made by its
steps - in the same task and context, nested in the handler's await, where
the reference makes them. Events are never lent: a generator cannot yield
from inside an await. Calls not made when the consumer leaves go back to
the drive that asked (`take_back`, `end_borrowing`), in the order they
were asked. A cancellation of the turn's call finds the future its
coroutine waits on through the drive that steps it (`CallCtl::server`).

What is not served: a handler that awaits `next_` from another task it
made (`asyncio.create_task(next_(ctx))`). The reference runs the tool in
that other task; here the turn's consumer is inside the handler and cannot
make the call for another task, and the handler waits for that task, so
the two would wait for each other. A body that waits for the turn whose
call made its awaitable says so (`TurnBody::asks_its_maker`: the `next_`
of a chain), and such an awaitable, made inside a stepped call and first
stepped by another task while that call is still being stepped, raises
`UnbuiltError` from that first step instead. A sync handler runs in the
call itself, so the `next_` it makes and hands to `asyncio.ensure_future`
is made inside the call too (`make` runs under the same `STEPPED` frame)
and is refused the same way, not left waiting. Awaited after the handler
returned it is not refused: the turn is not waiting for the handler then.

`test_rt_nested_await.py` (each test bounds its own wait; all of them time
out without the lending): the wrapped call in the handler's task and
context, a `next_` called twice, a handler that never asks, the wrapped
call's error out of `next_`, the consumer's cancellation unwinding tool
then handler, a handler inside a handler, the consumer's own calls after
the handler, a `next_` awaited from another task (refused, also when a
sync handler hands it to `ensure_future`) or kept past its handler (not
refused).

**After code of the host.** A body may give the drive a hook
(`TurnBody::after_host`) that the drive runs, with the GIL, on the thread
that just ran code of the host, before native code of the turn goes on: at
every step of the consuming task, before the answer of a call into the host
is handed to the turn (`inline`, `spawn_host`, `inline_blocking`, a branch's
task), after a sync call made right in the turn's poll, after a
`thread_safe` call, and after the loop queue's log records went to the
host's handlers. It is run at every such place, so it is a note, not
work: the engine's turn notes that code of the host ran, and its next
native read of the history looks at the messages that code may have
changed in place ([`engine-surface.md`](engine-surface.md)).

What the turn queues for the loop while the consumer polls it (its log
records, its `on_loop` jobs) wakes no loop: the step runs the queue before
it takes a request, before a sync call the turn makes right there, and
before it leaves.

## The handshake of a turn the runtime polls: spin, then sleep

An event is a lockstep handshake: the turn pushes it and waits for the
consumer's answer, the consumer takes it, runs its `async for` body, asks
for the next one and waits for the turn's next request. Both waits used to
end in a sleep and a wake-up (the worker parked until the relay woke it;
the loop slept in `epoll` until the turn's `write(2)`), about 25-50 us per
event on a loaded machine. For a turn the runtime alone polls, each side
first spins on what it waits for (`rt/spin.rs`): the worker on the answer,
the consumer's step on the next request. A request pushed while the
consumer is in its step wakes no loop (`attending`, a `SeqCst` flag/fence
pair with the push). A turn the consumer polls does not spin on a worker:
the consumer, back in its step, takes the turn over, which it could not
while a worker held it in a spin.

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
A record written under a native lock is kept by its thread until the lock
is let go and the poll returns; a poll that asks the consumer for something
puts those records on the queue first (`DriveShared::push`), since the poll
may go on - the wait for the answer spins - after the consumer took the
request.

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

## The collector and the runtime's threads

CPython traverses a container more than once in one collection
(`subtract_refs`, then `move_unreachable`), and a native object's traversal
reads state the runtime's workers change without the GIL: whether a native
lock is free, how many hold an `Arc`, whether a drive runs on an engine. A
child visited in the first pass and not in the second is left in the garbage
while the object still holds it: its weak references are cleared and its
`__del__` runs, although the check after the finalizers then keeps it. So the
binding puts a hook into `gc.callbacks` at import, and each traversal answer is
taken once per collection, between the hook's `start` and `stop`, and kept
(`crates/protocore-py/src/gc.rs`, `decided`). An answer about an `Arc` keeps
a weak count of its allocation until the collection stops, so no object a
finalizer makes between the passes takes its address and its answer. A lock is
read once per collection, the first time it is asked and only if it is free
then, never waited for: what that read visited is kept, each object with a
reference of the collection's own, and visited in every later pass, whoever
holds the lock by then; a lock found busy is not read in that collection.
The kept reference is counted by every count the collector takes after the
first traversal - CPython counts again after the finalizers
(`handle_resurrected_objects`) on every collection - so a later pass visits
each kept object for it, and again for the lock's own reference when a read
without waiting finds the lock still holding the object; visited once, a
cycle through the lock would look referenced from outside and go back to the
old generation alive at every collection (`test_rt_gc_cycles_freed.py`
counts the live instances with `gc.get_objects()`, which a weak reference,
cleared before that count, cannot tell). A lock busy in that read leaves its
own references out, which only keeps its objects for that collection. A
host that takes the hook out of `gc.callbacks` gets the answers of each pass
as they come, as before; `protocore.native.runtime_info()["gc_hook_installed"]`
says whether it is in place.
`test_rt_gc_traverse_stable.py` changes such state from a thread of its own
while the host collects.

A turn stream keeps its consumer's task by a weak reference (the task
itself only for a task that takes none, which it then reports to the
collector) and reports its event loop; a clear drops them. A task that keeps
the stream it stepped (its result, an attribute) is so no cycle and goes with
its last reference, as the pin's task that keeps the async generator it
stepped does: not at the collector's next pass, which with the incremental
collector of 3.14 may come thousands of turns later, while each such turn
holds its native state (`test_rt_stream_abandon_probe.py`,
`without_the_collector`; `test_rt_stream_cycles.py`, the `RssAnon` of a
thousand turns left mid-way). The drive, which the runtime's thread that polls the turn shares, keeps only a
weak reference to the consumer's task, and that task's context
(`task.get_context()`, in a copy of which the drive's later calls are made),
which the stream reports to the collector with the copies its gather
branches run in, so a context var whose value refers back to the task is no
way round the collection:
a stream left mid-turn in a cycle through its task is garbage the collector
finds while the turn still waits for its consumer, and once the stream goes
the turn is closed, as the pin's generator is left when it is collected
(`test_rt_stream_cycles.py`, with the pin's answer from
`test_rt_stream_abandon_probe.py`).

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

Every test of `test_rt_*.py` and `test_bridge_*.py` runs twice, once with
the consumer polling its turns and once with every turn on the runtime
(`conftest.py`: the fixture `turn_path`, `_inline_max_history`); a test of
one path only says so with `@pytest.mark.turn_paths(...)`, which a test of
another area uses to ask for both.

`crates/protocore-py/tests/test_bridge_*.py`: the callable adapter and the
generators both ways (`test_bridge_callable.py`), records and jobs before
the next request with a step made to wait for the turn every time
(`_settle_before_pop`, `test_bridge_order.py`), the spin
(`test_bridge_spin.py`), shutdown with runtime threads asking for the GIL
in an `atexit` hook and with the threadsafe wake-up (`test_bridge_shutdown.py`,
subprocesses), `exc_info` outside and inside a turn (`test_bridge_logs.py`),
a record written on a native thread under a mutex that is not a native lock
not waiting for the GIL, in order, the queue's overflow reported once, records
of linked crates not delivered (`test_bridge_logs_off_loop.py`), fifty tool
turns of an engine on the native provider over one pooled keep-alive
connection of a real socket, under a watchdog (`test_bridge_native_provider_turn.py`),
the wait of a foreign verdict (`test_bridge_host_error.py`), the native
monotonic clock on `time.monotonic()`'s base: the run start a turn stamps
and a start the host stamped long ago against the deadline
(`test_bridge_clock.py`; `SystemClock::monotonic` reads
`clock_gettime(CLOCK_MONOTONIC)`, as CPython does), a snapshot as plain
JSON equal to the one before, no dict or list shared between two snapshots,
a wrecked snapshot not showing in the next, and the snapshot of a history
that grew, was cut, rebuilt or changed in the middle
(`test_bridge_snapshot.py`).

## Known differences

* `classified_reason` of the terminal `error` event is the verdict's own
  value (`getattr(reason, "value", reason)`, 429 stays an int) when it is
  JSON data; another object is carried as its `str()`, with a WARNING
  `DIAG query.classified_reason_not_data` naming its type.

## Where it stopped

- The binding crate has `test = false` (an extension module cannot link a
  test harness), so the bridge is tested from Python only.
- The engine's wrappers are the engine-surface area's; `thread_safe` and the
  port adapters are the compat area's.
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
- The order in which the host sees the calls of the branches. The pin's
  `gather` runs each branch as a task, and a task awaits a coroutine of the
  host that does not suspend (an in-memory store's `get`, a `record_request`)
  without giving the loop back: a branch runs all its calls up to its first
  real suspension before the next branch runs, `rec0 start0 rec1 start1 rec2
  start2`. A turn its consumer polls keeps that order: a call a branch makes
  in the consumer's poll is a task started right there, eagerly
  (`asyncio.Task(..., eager_start=True)`, `DriveShared::start_eagerly`), and
  a call that ends without suspending is answered within the same poll, so
  the branch makes its next call before the next branch is polled. A loop
  with a task factory of its own gets its tasks from the factory, started on
  its next round. Once a call really suspends the turn goes to the runner,
  and from then on - and for the whole of a turn on the runtime alone - a
  branch's next call is started when the native code has seen the end of the
  previous one, on the next round of polling the branches, so all the calls
  of a round start in one step of the loop: `rec0 rec1 rec2 start0 start1
  start2`. Branches that make different numbers of calls before their long
  one fall out of step there: a tier-2 batch over a Python blob store whose
  units read the store a different number of times can run its summariser
  calls one after another instead of side by side. Keeping the pin's order on
  the runtime would take the native code deciding a branch's next call inside
  the step of the loop that ends the previous one, so either the loop's
  thread waits there for a worker (a hold of the loop each call, which is
  what a turn on the runtime alone exists to avoid) or the other branches'
  first calls wait until each branch has started its next one (the branches
  one after another, which the batch width and the shared deadline of the
  summariser rule out). Test: `test_bridge_branch_eager.py`.
- The loop's thread never wakes a task of the runtime itself (`rt/handoff.rs`):
  a wake of the turn's own waker is lock-free and made where the answer is
  sent, and when it has to reach the runner, as any wake of another task of
  the runtime, it goes through the relay. An answer, an acknowledged event
  or the start of a runner is stored lock-free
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
