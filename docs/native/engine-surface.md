# Native port: area `engine-surface`

QueryEngine as a Python object and its surface.

Written by this area only (`export/owners.d/engine-surface.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- The facade's `QueryEngine`, `QueryEngineConfig`, `RUN_MODES` and
  `REASONING_EFFORTS` come from the extension
  (`export/facade/native.d/engine-surface.toml`). Every other name of
  `runtime/query_engine` and every name of `runtime/query` is still a stand-in.
- Under the object is the crate's engine (`protocore::runtime::query_engine::QueryEngine`):
  its ports, config, state, run-scoped state, stop flag and turn. Bound so far:
  `history` (a live sequence, below), `state` (read and plain assignment),
  `transition_to`, `turn_count` (read and write), `is_terminal`,
  `has_final_answer`, `turn_id()`, `run_state`, `config`, `rc`, the ports,
  `stop()`, `stop_requested`, `_stop_requested`, `_current_turn_task`. Every
  other member of the pin's `QueryEngine` (`snapshot`, `rearm`,
  `record_tool_call`, `begin_evidence_collection`, …) raises `UnbuiltError`
  naming it, so a test that needs one is a `stub`, not a failure.
- `engine.run(msg)` is a real async generator over the bridge's `TurnStream`
  whose body is the crate's drive: admission (`QueryEngine::admit`) on the
  loop's thread at the first `__anext__`, then `QueryEngine::drive` on a
  worker, with the native snapshot (`EngineSnapshot::shared()` as the
  engine's `EngineSeams::snapshot`). A text turn without tools gives the
  pin's events payload for payload, less `tool_surface_advertised` (the
  stream area's) — `crates/protocore-py/tests/test_engine_surface_turn.py`
  runs the same turn on the pin and on the wheel and compares.
- The extension's native twins of the in-memory provider, blob store and
  event stream (`protocore._rs._testing`, private) are taken as their native
  ports when the object is exactly that class with nothing set on the
  instance; anything else (a subclass, a method replaced on the instance, a
  host's own object, the pin's Python adapters of `protocore.tests_support`)
  goes through the compat lane. The engine's tests and the benchmark build
  the native turn on the twins.
- Events reach Python as the leaves area's native `TurnEvent` holding the
  crate's event (`bind::leaves::events::turn_event_to_py`), without JSON.

## How the engine object is built

| Piece | Where | What it does |
|---|---|---|
| `QueryEngineCore` | `crates/protocore-py/src/engine/core.rs` | the native engine object (`protocore._rs.QueryEngineCore`, `frozen, dict, weakref, subclass`): ports, host-attribute mask, `stop()`, `_current_turn_task`, `_stop_requested`, `run_state`, `config`, `rc` |
| `QueryEngine` | `crates/protocore-py/src/engine/wrapper.py` | `class QueryEngine(QueryEngineCore)` made by the extension at import, `__module__ = "protocore.runtime.query_engine"`, published in `protocore._rs.runtime.query_engine`; the facade re-exports it (kind stays `native`, the generator and the source map are unchanged). Its only Python is `run`, a real async generator: `inspect.isasyncgenfunction`, `athrow`/`aclose` are the language's own |
| `QueryEngineConfigCore` / `QueryEngineConfig` | `engine/config.rs`, `wrapper.py` | the pin's frozen dataclass: the native base binds the constructor from the catalog (`types::dataclass::bind_init`), runs the pin's `__post_init__` checks and normalisations, and has a getter and a setter per field (`pin_surface.rs`). The Python subclass carries only the frozen `__setattr__`/`__delattr__` (see below) |
| `StopEvent` | `engine/stop.rs` | `_stop_requested`: the crate engine's `StopFlag` for the turn, the `asyncio.Event` API for Python (`is_set`, `set`, `clear`, `await wait()`) |
| `EngineTurn` | `engine/turn.rs` | the `TurnBody` a `run()` opens: the crate config made again from the Python one, `admit`, then `drive`; a `TurnError` becomes the consumer's exception (`Unbuilt` → `UnbuiltError`, admission → `ValueError`, a transition → `InvalidStateTransitionError`) |
| `BindingHost` | `engine/host.rs` | the crate's `EngineHost`: `has_attr` is the mask bit, `call_attr` and a replaced `_persist_snapshot` run through the trampoline in the consumer's task, a replaced `context_manager.build_context` (settled at turn open, `EngineCell::host_build_context`) is called through it for every request with the pin's keywords and its bundle read back, `enter_drive`/`leave_drive` set and clear `_current_turn_task` on the loop's thread, in order with the drive's events |
| `config_to_native` | `engine/convert.rs` | the Python config as the crate's (collaborators through the port detector, the Python object kept as `host`), validated by the crate |
| `pin_surface.rs` | generated | the mask names and bits, the names only a host sets, the pin's 259 `QueryEngine` members, the config's fields in order |

### Ports are reassignable

The constructor's collaborators are kept twice: the Python object itself
(`engine.llm is provider`) and the port made of it
(`compat::detect::*`), in the crate engine's `ports_cell()` (`ArcSwap<Ports>`). A setter
classifies the new object and swaps it in (`ports.rcu`); a running turn reads
`ports.load()` at each call and so sees an assignment at its next call, as
the pin reads `self.llm` at request time. Reassignable: `llm`, `tools`,
`events`, `hooks`, `skills`, `blobs`, `provider_chain`, `background_pool`,
`lifecycle_hooks`, `tool_outcome_store`, `tool_safety_policies`,
`compaction_llm`, `turn_policies`, `config`, `run_state`.

`tool_safety_policies=None` (the core's defaults) and `()` (none) are told
apart by the object kept and by `Ports::tool_safety_policies_default` (true
for `None`), which the permission gate reads. `engine.config = cfg` stores the
crate's config made from `cfg`.

`turn_policies` is the host's registry object; its `policies` are read when
it is assigned (the pin's registry is immutable) and become
`Ports::turn_policies` through the compat `ITurnPolicy` port, which the turn
merges into the core's set by name at its start (`_effective_policies`). An
object without `policies` fails at the assignment, where the pin would fail at
the next turn. A host policy reaching `apply` needs the native `TurnContext`
(types/policies); until then the turn stops there with `UnbuiltError`.

`compaction_providers=[…]` is wrapped as the pin wraps it:
`SummariserLadder(rungs, fallback=_weak_fallback(engine),
per_call_timeout_seconds=rc.compaction_summary_timeout_seconds)` from
`runtime.context.session_compaction`, made before anything else of the engine,
becomes `compaction_llm` (its port is the ladder object), and its `rungs` are
`Ports::compaction_providers`. The ladder and `_weak_fallback` are the
context-manager area's stand-ins today, so the constructor raises their
`UnbuiltError`.

The constructor makes `_tool_shared_state_lock = asyncio.Lock()` and puts it on
`run_state.tool_shared_state_lock` before the crate takes the state's handle
(`query_engine.py:1797-1807`).

### `__new__` and `__init__`

`QueryEngineCore.__new__` takes anything and builds nothing; the Python
class's `__init__` has the pin's signature (so `QueryEngine()` and an unknown
keyword fail with the pin's `TypeError`) and calls `_init_native`, which builds
the crate engine once. `QueryEngine.__new__(QueryEngine)` alone is the pin's
object without `__init__`: its `__dict__` works, every engine member raises
`AttributeError`, assigning a port raises `RuntimeError` (there is no engine to
hold it). A second `__init__` on a built engine raises `RuntimeError` rather
than rebuilding the native engine under live references (the pin re-runs its
body).

### Host attributes

`export/scripts/scan_host_attrs.py` reads off the pin every name the package
reads or writes on an engine with `getattr`/`hasattr`/`setattr` (a literal or
a module's string constant) and every method the pin's tests replace on an
instance, into `export/surface/host_attrs.toml` (name, kind, readers
`file:line`, the calls made through the value, the `getattr` default,
writers). At the pin: 36 names — 17 state fields, 3 ports, 13 names only a host
sets (`persist_history_delta`, `persist_session_history`,
`persist_live_control`, `reload_live_control`, `persist_correctness`,
`list_rule_files`, `rule_files`, `rule_project_roots`, `_tool_dispatcher`,
`_outbound_system_normalized_warned`, `_deep_plan_reasoning`,
`_longfile_*` ×3) and 3 seams (`_persist_snapshot`, `needs_compaction`,
`needs_emergency_compaction`). The host-only names and the seams get a bit
each (17 of 64).

A bit answers `getattr(engine, name, None) is not None`, the reference's
question: an instance value (`__setattr__`; `None` counts as absent, `del`
falls back to the class) wins over the class, and the class's bit is set when
the object's class defines the name as something other than `None` and other
than `QueryEngineCore`'s own member (a subclass's `reload_live_control`, an
overridden `_persist_snapshot`). The class bits are read at construction and
again at every `run()`.

The object has a real `__dict__`; `__setattr__`/`__delattr__` call
`PyObject_GenericSetAttr` (so properties and `__dict__` behave as on any
object) and then set or clear the name's bit in `EngineCell::host_mask`. The
turn tests the bit without the GIL where the pin calls `getattr(engine,
name, None)` (`EngineCell::host_has`). A name only a host sets raises
`AttributeError` while it is not set, as on the pin.

The same scan writes `export/surface/query_private.toml`: the 79 private
names of `protocore.runtime.query` the pin's tests reach (60 functions, 9
coroutines, 8 async generators, 1 class, 1 value), for the glue of the
turn's modules. The gate checks all three files are the pin's
(`export/gate/gate.d/engine-surface.toml`).

### Slot attributes: other areas' private attributes of the engine

The pin's tests read and write private attributes of the engine
(`engine._pending_read_paths`, `_longfile_*`, `_terminal_call_forced*`,
`_soft_stop_*`, …). On the wheel each is a *slot* over the crate engine's own
state, registered by the area that owns the state
(`crates/protocore-py/src/engine/slot_attrs.rs`):

```rust
slot_attrs::register(py, SlotAttr { name: "_x", area: "terminal", get, set, del: None })?;
```

with `get: fn(&QueryEngine, Python) -> PyResult<Py<PyAny>>`,
`set: fn(&QueryEngine, &Bound<PyAny>) -> PyResult<()>` and an optional
`del: fn(&QueryEngine) -> PyResult<()>`, called from the area's own
`register()`.

- `engine._x` - `__getattr__` asks the registry before the pin-member
  fallback. A getter that raises `AttributeError` is a name the pin has only
  once something set it: `hasattr` is false and `dir()` leaves it out.
- `engine._x = v` - `__setattr__` calls the setter; nothing goes into
  `__dict__`, so the write is what the next turn reads, and a re-arm that
  starts the state over starts the attribute over.
- `del engine._x` - the deleter, or `AttributeError` naming the slot as engine
  state when it has none.
- `dir(engine)` - `object.__dir__` plus every slot whose getter answers.
- A name registered by two areas, or one `QueryEngineCore` defines itself (a
  property or method would shadow the slot), fails the extension's import
  with both areas named.

`del engine._steer_queue` and `del engine._follow_up_queue` delete the
attribute, as the pin's engine does (`held.rs::deleted_marker`,
`QueryEngineCore::delete_queue`): the queue is emptied as an assignment of
`[]` empties it (the list handed out earlier keeps its items and is the
engine's no more), and a marker is held for the name, so that a read, a
`hasattr`, `dir(engine)` and every use of the engine that reads the queue (the
snapshot, a turn) behave as the pin's engine without the attribute
(`AttributeError`); assigning the name again takes the marker out. A second
`del` is an `AttributeError`. Test: `test_engine_surface_delete_queues.py`.

The area's own slot is `_terminal_only_active` (`EngineState::terminal_only_active`).
The test build adds `_slot_attr_probe` over `turn_count` and
`_slot_attr_register_twice()` for `crates/protocore-py/tests/test_engine_surface_slots.py`.
Real methods (another area's `#[pymethods] impl QueryEngineCore`) are found by
the ordinary lookup and never reach `__getattr__`, so neither the registry nor
the pin-member fallback masks them.

### Other bindings reach the engine through `engine/view.rs`

`native_engine(obj)` is the crate engine under an engine object (a handle),
`engine_view(obj)` its `EngineView` with the same `EngineSlots` the turn
reads. Any other object is a `TypeError`; an object `__new__` made without
`__init__` an `AttributeError`.

`engine.context_manager` is `QueryEngine::context_manager()` (the turn's own
manager) as one `ContextManager` object while the crate keeps that manager;
assigning the extension's `ContextManager` hands its state to the turn, any
other object raises `UnbuiltError`. The summariser (`compaction_llm`, the
ladder's rungs) is in the ports before the crate engine is made, so the
crate builds its manager over it as the pin builds `ContextManager` after
`compaction_llm`.

### Host callables and swaps

- `config.pre_terminal_self_verify_trigger` becomes
  `QueryEngineConfig::pre_terminal_self_verify_call` wherever the binding
  makes the crate config (`engine_config`: `__init__`, `engine.config = …`,
  every admission, `snapshot()`/`resume_from_snapshot`): a `HostFn` called
  synchronously with the engine object itself, held by a weak reference; a
  falsy answer declines, a truthy non-`str` is a `TypeError`, an exception
  travels as the host's error (`engine/self_verify.rs`).
- `EngineHost::provider_replaced` (a chain advance in the turn) sets
  `engine.llm` to the host object behind the new provider
  (`LlmProvider::host_object`) without classifying it again, and
  `engine.config` to `dataclasses.replace(config, model_name=…)`. A provider
  of native code only leaves `engine.llm` as it was.
- The extension's `InMemoryLLMProvider` counts attributes set on its
  instance; the engine's native port of it (`engine/watched.rs`) goes through
  the host adapter at every call once anything was set since the port was
  made, so `engine.llm.stream_with_tools = fake` reaches the next request.
  The in-memory blob store, event stream and hook manager count the same
  way (`Watched<dyn BlobStore | EventStream | HookManager>`), so
  `engine.hooks.list = fake` or `engine.events.emit = fake` after
  construction reaches the next call, and `del` of the patch puts the native
  method back.

### A host attribute is `getattr(engine, name, None) is not None`

Beside the masked names, `EngineHost::has_attr` answers for any other name
whether the host put a value other than `None` in the instance's `__dict__`
(kept as a list of names by `__setattr__`/`__delattr__`, read without the
GIL). The snapshot refuses such a name (`HOST_SNAPSHOT_ATTRS`) with
`UnbuiltError` instead of writing its default. A member of the pin's engine
that is neither a slot nor an attribute of the class (the names whose read
raises `UnbuiltError`) is not put in `__dict__` at all: `engine.name = v` and
`del engine.name` raise `UnbuiltError` too, because a stored value would
answer the next read while the turn never sees it. Only the names a host
attaches on the pin (`HOST_ONLY`: `_REARM_ATTACHED_DROPPED`,
`_REARM_ATTACHED_KEPT` and the masked seams) and names that are not the
pin's are kept in `__dict__`; before `__init__` built the engine nothing is
refused. `_tool_call_truncated_recovery_count` is a slot over
`per_turn.tool_call_truncated_recovery_count`, the counter
`TruncatedToolCallRecoveryPolicy` spends and `run()` zeroes. The prose
gate's latches `_finalize_prose_gate_used`, `_pointer_answer_repair_attempts`
and `_pointer_answer_repair_released` are slots over the `EngineState`
fields of the same names: the one store `AnswerFloorPolicy` reads and
spends, the snapshot writes, a resume restores and a re-arm starts over
(none of them is in `_REARM_PRESERVED_ATTRS`). `_tool_dispatcher` takes any value, as on the pin: a `ToolDispatcher`
(a subclass included) becomes the engine's `Ports::tool_dispatcher` at the
assignment, and the serial dispatch, the deferred drain of a fanned-out batch
and the replay's consecutive-error cap go through it as
`_ensure_tool_dispatcher` (`query.py:13564`) makes them; anything else is
passed over; `del` and a re-arm drop it. The port is made when it is
assigned, so a turn asks the host nothing to find it; what the cap reads off
it is read again when the object changed ([`dispatch.md`](dispatch.md)). A
dispatcher that defines `_apply_consecutive_error_cap` or `_error_signature`
(on the instance or a class) is refused with `UnbuiltError` at the
assignment or at the next application of the cap (the crate applies the cap
itself, with the object's roles and classifier). The warning latch
`_outbound_system_normalized_warned` takes any value too: its one reader is a
normalisation the native turn refuses loudly. The other masked seams
(`core::NATIVE_UNREAD`, `needs_compaction = None`,
`needs_emergency_compaction = None`) are refused with `UnbuiltError`, and a
turn (`run()`, `_query`) of a class that defines `_tool_dispatcher` or the
latch is refused when it opens: the pin's turn would honour such a seam, the
native turn would not. The host seam is bound from
`__init__`, not from the first `run()`. A slot setter given a value the
native state cannot hold raises `UnbuiltError` naming the slot: the pin's
attribute takes any value, so a `TypeError` would be an answer the pin never
gives.

### Names of `runtime.query`

- `_plain_stop_answer_floor_applies(engine)`,
  `_suppress_terminal_only_meta_text(engine)`: `query::terminal`'s
  predicates (translated here, the terminal area being closed). The prose
  gate's latches `_finalize_prose_gate_used` and
  `_pointer_answer_repair_attempts` are read off the native engine's state,
  the same fields the turn spends and the slots write. The terminal tool's schema is read through the registry
  port on the calling thread (a `CallCx` on a `NativeDrive`).
- `_query(engine)`: not an async generator; it resets the per-turn state
  when called and returns `_projected_turn_events`, an async generator over
  the native turn that runs `query::drive_prepared` (no admission, no
  turn-start/turn-end snapshot, no `_current_turn_task`). It calls the
  crate's `query::drive_prepared` directly rather than
  `QueryEngine::drive_prepared`, which would reset a second time at the
  first step where the pin resets only at the call.

### `stop()` and `_current_turn_task`

`stop()` is the pin's word for word: set `_stop_requested`; if
`_current_turn_task` is a live task other than `asyncio.current_task()`,
`task.cancel()`. On the native turn the driving task is the consumer of the
`TurnStream`, so that cancellation is thrown into `TurnNext.throw` and reaches
the turn as its `CancelSignal` (or the host coroutine being stepped), the path
the bridge already has. `_current_turn_task` is a real read/write attribute
(`EngineCell::current_task`, plus `driving: AtomicBool` for the crate); the
turn sets it after its opening snapshot and clears it first in its closing
part: the crate calls `EngineHost::enter_drive` after its opening snapshot
and `leave_drive` first in its closing part; the binding sets the consumer's
task there (the drive's `LoopSlot::task`) by a job on the loop's queue, so
the consumer sees it before the drive's first event and sees `None` before
the drive's end.

### `run_state`

The constructor builds `RunScopedState(rc=config.rc)` as the pin's does.
`engine.run_state = X` keeps `X` itself; a native `RunScopedState` is handed
to the crate by `contracts_core::run_state::native_handle` (the same `Arc`
while the Python object lives), so the turn and the host share one state.
The constructor puts its `_tool_shared_state_lock` on the state first.

### `engine.history`

A live sequence (`engine/history.rs`, `EngineHistory`) over the crate's
`HistorySnapshot`, one object per engine. `append`/`extend` push onto the
persistent list and store it with `QueryEngine::set_history`, which sizes
only what was added (a 3 000-message history built by `append` costs the
turn nothing extra); `insert`, `pop`, `remove`, `sort`, `reverse`, slices,
`__setitem__`/`__delitem__` rebuild the list once; `engine.history = […]`
sets it whole. A message object put in is the object read back
(`engine.history[-1] is msg`): the sequence keeps the Python object of each
message allocation it holds and forgets those no longer in the history
(amortised). A message the turn appended gets one Python object on its
first read. Differences from the pin's `list`: the sequence is bound to the
engine, so `h = engine.history; engine.history = []` leaves `h` reading the
new history; `isinstance(engine.history, list)` is false. The message
`engine.run(msg)` admits is `msg` itself: its allocation goes into the
history with `msg` remembered as its object (`QueryEngine::admit_shared`),
so `engine.history[-1] is msg`, the provider's request hands `msg`, and a
change made to it in place is watched as for any message put in
(`test_engine_surface_user_message.py`).

### A message changed in place

On the pin the history is a list of the Python objects, so
`engine.history[-1].metadata.pop(k)`, or a change through an alias kept
earlier (`d = m.metadata`), is what the turn, a predicate or a snapshot
reads next. The native turn reads the crate's messages, and Python changes
a dictionary without a call the extension sees. So:

- **Which messages are looked at.** A message can change in place only once
  it has handed Python something that can change: its `metadata`, a block
  that carries a dictionary (`ToolResultBlock`), its `reasoning_items`. The
  types area tells every hand-out (`types::model::on_handed_out`) and
  `engine/history.rs` logs the message's allocation; each history reads the
  log from where it stopped and watches the messages of its own among them.
  A message put into a history after it handed something out is watched
  from then (`append`, `extend`, `__setitem__`, assignment). The log is one
  for the process, so a message held by two engines is watched by both. A
  message whose role, text blocks or `created_at` were read is not watched:
  none of that changes.
- **The look.** `EngineHistory::sync` asks each watched message how it
  stands against the value the history holds for it
  (`types::message_standing`: the metadata compared in place, the blocks
  and reasoning items by whether one can have changed). A message that
  stands for another value now gets a new allocation, which takes the old
  one's place in the crate's history as one write under the engine's lock
  (and is sized, as every write of the history is). The Python object stays
  the object of that place. Everything keyed by a message's allocation
  follows by itself: the look's write is a new list (a new table of facts,
  a new trie), so the facts kept with the history are folded again from
  its first message (`ports::history::HistoryFact`), and the token
  estimate and the kept dump of the snapshot are made again for the
  changed message. A reader that kept the list across code of the host
  (the request of a round, after `TOOL_RESULT_EVICTED` and after the
  catalogue's await) takes the changed messages in by their places
  (`QueryEngine::changed_in_place`), as long as nothing but a look
  replaced the list meanwhile.
- **When: before a native read of the history, after code of the host.**
  The reference notices a change in place when it reads the history, so
  the look is made there: `QueryEngine::history()` of the crate runs the
  engine's look first (`StateCell::fresh`, the binding's
  `engine/history.rs::look`). It does something only when code of the host
  ran since the last look: a call from Python that reached the engine
  (`QueryEngineCore::engine`), a step of the task that consumes a turn, the
  answer of a call into the host, a call made right in the turn's poll
  (`rt::drive`: `after_host`) each leave a note, one atomic write, and the
  read takes the note. So a turn looks once for every stretch of the
  host's code that is followed by a read of the history, not once per
  event, and a call that reads no history (`engine.state`) looks at
  nothing.
- **No read gets past the look.** The history sits in the engine's state as
  a `LiveHistory`: appended to and replaced freely, read only by
  `s.history.read(&fresh)`, and a `HistoryFresh` is made by nothing but
  `QueryEngine::fresh()`, which runs the look. A read of the history that
  skips the look does not compile, and neither does a turn that keeps a
  `HistoryFresh` across an await (code of the host may run there): the
  proof is not `Send`. A proof taken and read within one stretch of native
  code is what the type can tell; every reader takes it right before its
  read. The look's own access to the list without a proof
  (`LiveHistory::held_for_look`) is hidden from the documented surface. The reads under the engine's lock
  (admission, the snapshot's fields, the prompt anchor) take their `fresh`
  before the lock.
- **The look and the locks.** The look needs the GIL and is never made
  under a native lock: `fresh()` is called before the engine's lock is
  taken (the engine's lock is the outermost, so no lock is held there; a
  debug build asserts it). The thread decides how. The loop's thread
  polling the turn, or a host thread calling in, holds the GIL or takes it
  right there. A worker of the runtime does not take the GIL: it asks the
  loop through its drive's queue and waits for the answer
  (`on_loop_blocking`, as it reads the loop's clock); the loop's thread
  never waits for a worker, so the wait ends, and a loop that is gone
  leaves the note for the next reader. Inside the look the changed
  message is put in its place under the engine's lock, with Python
  objects made and released outside it.
- **What it costs.** Nothing while no message of the process has handed out
  anything that can change: an atomic read at each read of the history.
  Otherwise a look costs about 0.3 us (an idle machine) to 0.8 us (a loaded
  one) for every watched message, changed or not, and a message nothing
  else holds is watched only until the first look after its hand-out
  (below). On the runtime's path the look is one callback of the loop, so
  it is what holds the loop. A host that keeps an alias of the metadata of
  **every** message of a long history pays that look about ten times a text
  turn and twenty times a turn with a tool call; `bench/turn_bench.py
  --only held` measures that and the host that reads every metadata and
  lets it go, with the longest hold of the loop (the numbers are in
  `docs/native.md`, "Silent differences the owner decides on", item 1). A
  changed message costs the fold of the history's facts once more. A look made in the turn's poll is
  part of the consumer's step and is counted against the step's budget
  like any other work of the poll.
- **A message that is no longer a message.** A message's `metadata` and a
  block's dictionary take any object, as on construction: the crate's
  value holds what of it is data (a value that is not data reads as
  `null`). A message whose reasoning items hold a value that is not data
  cannot be read as a message at all, and the history cannot hold what the
  reference would read, not even a key changed correctly beside it. The
  look keeps what went wrong (`history::Watch::failure`) and the message
  stays watched; the look itself cannot raise into the read it precedes,
  so the next place that can raise does, with `UnbuiltError`: the
  admission of a run (which looks first and refuses to start), the turn
  itself (a look of the turn that fails cancels the turn at its next
  await, refuses its events from then and ends it with the error), and
  every call from Python that reaches the engine
  (`QueryEngineCore::engine`), which looks again first: while the message
  still does not read, each call raises; once Python takes the value out,
  the look reads the message as it stands, changes beside it included.
- **What is not seen.** A block object the host kept and changed before the
  message that was built from it handed anything out
  (`b = ToolResultBlock(...); m = Message(content_blocks=[b]);
  b.metadata[k] = v` with `m` never read): `types::current_message` reads
  such a message as its Rust value. A field written past the model
  (`object.__setattr__(m, "metadata", {...})`, a write into `m.__dict__`)
  on a message nothing was read from. An object that is not the native
  `Message` class. A change made by another task of the loop while the
  turn waits on the runtime for a native timer (a backoff, a retry's
  delay): no code of the host the turn knows of ran, so nothing notes it,
  and the turn reads on without a look until the next step of its
  consumer or the next answer of a call into the host; the pin's
  generator, resumed after its `asyncio.sleep`, would read the change. It
  is the class of the turn on a worker against other tasks of the loop
  that is accepted in `docs/native.md`. `tests/test_engine_surface_inplace.py`
  holds what is seen: a key popped, a value changed under the same keys, a
  change through an alias, a block's own dictionary, a message opened
  before it was put in, one message in two engines, a history far behind
  the log, a change made between two events of a turn, a change in the
  turn's own next request, a change made in answer to
  `TOOL_RESULT_EVICTED`.
- **A message nothing else holds rests.** While Python holds no reference
  to what a message handed out, nothing can change it, and it need not be
  looked at. So a look that finds a watched message standing for its own
  allocation asks the types area to take its handed-out fields back
  (`types::rest_message`); one that did is no longer watched, and its next
  read of `metadata`, `content_blocks` or `reasoning_items` finds them held
  back, hands them out again and tells it, as a first read does. It is
  proved, never estimated, and any doubt keeps the message watched: the
  instance dictionary must be held by the object alone; each field by the
  dictionary and by the model's own host objects, counted exactly
  (`HostFields::refs_to`: a non-empty `metadata` and the blocks are held
  there once, beside the dictionary; reasoning items are not; a clone that
  shares the set makes the count unknown); every container under a field
  by the container it sits in alone, down to `str`, `int`, `float`, `bool`
  and `None`. A subclass, a key that is not a declared field, a type the
  check does not know, a block that handed something out of its own, a
  message changed in place before (it stands for a value its allocation
  does not hold): watched. An alias anywhere keeps it watched: a kept
  `m.metadata`, a nested list or dict of it, a closure or a global holding
  one, `copy.copy` of it (which shares the nested containers),
  `copy.copy(m)` (which shares the dictionary). `copy.deepcopy` does not.
  The cost then follows what the host holds, not what it read once: a host
  that reads every message's metadata and lets it go pays one full look,
  after which the turn looks at nothing. Equality, hashing and copies,
  which fill the instance dictionary with every field, hand out what they
  filled like a read (`types::model::materialized`). What differs from the
  pin: `id()` of the reasoning items read before and after a rest is not
  the same object's (the metadata and the blocks come back as the same
  objects), which only a host that kept the number and not the list can
  see.

### Why the config's frozen `__setattr__` is Python

A native `tp_setattro` makes CPython refuse `object.__setattr__(cfg, …)`
("can't apply this __setattr__ to … object"), which the pin's own
`__post_init__` and two of its tests use. CPython's check skips a class whose
`tp_setattro` is the Python-level slot, so the frozen methods live in the
one-class Python subclass (what `@dataclass(frozen=True)` generates on the
pin), and `object.__setattr__` reaches the field's native setter.
`cfg.__dict__` is a dict of the fields. Copying goes through
`_rebuild_query_engine_config(cls, fields)`: `copy.copy` works, and
`copy.deepcopy`/`pickle` fail on the `mappingproxy` of `tool_group_loads`,
as on the pin.

## Values the state cannot hold

The pin's engine takes any value on any attribute; the native engine keeps
its attributes as typed state. A value a slot cannot convert, a non-`bool`
given to a flag slot, a value the typed setters of `turn_count`,
`total_usage` and `_stop_requested` refuse, and a list holding an item the
state's list cannot hold are *held* by the engine object as the host's own
object (`engine/held.rs`), never in the instance's `__dict__`:

* reading the attribute gives the held object back;
* `del` or an assignment of a value the state can hold takes it out;
* a re-arm lets go of every held value but those of `_REARM_PRESERVED_ATTRS`;
* while a value of an attribute the turn reads is held, every use of the
  native engine through the engine object (`QueryEngineCore::engine`: a
  turn, a snapshot, a module function) raises `UnbuiltError` naming it;
* a held value of a continuity record (`held::SNAPSHOT_ONLY`: the run's
  records and `last_heartbeat_ms`, which only the snapshot reads) refuses
  only the snapshot, and so does a non-empty record list while the snapshot
  does not carry the records (`EngineCell::records`, answered as the
  snapshot's `has_attr`).

The checks are atomic loads; an engine with nothing held pays nothing else.
`context_manager` is not held: its setter refuses a manager whose methods the
native turn would not call, which is a seam rather than a type.

### One object per attribute

A slot builds a new object of the state on each read; the pin's attribute is
one object until something assigns it. So the engine object remembers the
object each slot last read as (`QueryEngineCore::remembered`), made on the
first read from the host, and reads as it again while the state's value is
equal to it. An assignment or `del` forgets it; a re-arm forgets those of the
attributes it starts over. `_exact_token_counts` and
`_candidate_delivery_gate` are objects the engine makes once: read, each is
the first object made until it is assigned. The turn never reads or makes
these objects.

### Attributes the native turn never moves

These hold the pin's `__init__` value for the whole life of a native engine,
because the native turn never produces what moves them: they belong to
paths the native turn refuses loudly.

| attribute | why it never moves |
|---|---|
| `_pending_public_message_start`, `_pending_public_reader_turn_events`, `_holding_reader_message` | the reader-envelope hold of a gated candidate delivery; the native turn refuses a gated delivery (`query::project_public_turn_event`) |
| `_pending_rules_activated` | the rules a filesystem touch newly activated; rules discovery is refused on (`query::skills`) |
| `_candidate_delivery_gate` | a value of the config (`verification_delivery`, `run_id`, `root_run_id`), which the native turn reads instead; read, it is built from the config as it stands |
| `_exact_token_counts` | the exact-count cache; exact counting is refused natively when it would count |
| `last_heartbeat_ms` | the host's own beat, carried by the snapshot only; until the snapshot carries it a value other than `0` is held |

Each reads as that value; assigning an equal value is no change, and any
other value is held (above).

### Live lists

The frozen items of `active_rule_paths`, `discovered_rules` and
`session_grants` read as one object while the state's value at the place is
equal to it: the object put in, else the one made at the first read
(`state_list.rs`, `remembered_object`). The lists the pin's turn assigns
afresh rather than changes in place - `usage_rows`
(`engine.usage_rows = append_usage(...)`), `_steer_queue` and
`_follow_up_queue` (the live-control functions and the queue injection) -
cut off the sequence handed out before: the crate notes the replacement
(`QueryEngine::replaced_lists`) and keeps the old items for the first such
sequence, which becomes a plain list of them, while the attribute reads as a
new sequence (`test_engine_surface_turn_replaced_lists.py`).

`open_intents`, `active_rule_paths`, `discovered_rules`, `session_grants`,
`profile_audit`, `usage_rows`, `lanes`, `spans`, `_steer_queue` and
`_follow_up_queue` are one sequence per engine over the engine state's fields (`engine/state_list.rs`),
the attribute's list until the attribute is given another one (an assignment
or a resume): the sequence handed out so far then becomes a plain list of the
items it held, the engine's no more, as the pin's old list is, and the
attribute reads as a new sequence. A list
operation applies to the facade's objects of the state and puts the result
back with a compare-and-swap on the state. A record of `open_intents` put in
or read out stays attached to the engine's record (`mutable::Hooks` on
`IntentRecord`): field reads take in the state's record, field assignments
write it back, to every place of the list that holds it; a record another
engine's list holds is refused (`UnbuiltError`). A `UsageRow`, `Lane` or
`Span` put into `usage_rows`, `lanes` or `spans`, or read out of it, stands
for the record at its place the same way (`engine/items.rs`), so
`mark_diverged(engine.lanes, id)` changes the engine's lane; one the list
lets go of keeps the record as it last was. A container inside a record the
engine holds - a row of `profile_audit`, `Span.attributes`,
`IntentRecord.reserved_result_ids`, and `_last_request_manifest` - reads as a
read-only copy (`engine/frozen.rs`): a change in place raises
`UnbuiltError`, and a changed copy assigned is written. The paths and the
frozen records (`RuleFile`, `CommandGrant`) read as new objects of the
state's values. A list operation whose
result holds an item of another type makes that list the attribute's held
value (above).

A builtin `list` assigned to `_steer_queue` or `_follow_up_queue` is the
queue, as on the pin: the attribute reads that list (`engine._steer_queue is
q`), and its items are put into the engine state before every native read of
the queues - the crate's look before a read (`QueryEngine::fresh`, which the
queue readers and `replace_live_queues` make), after code of the host ran -
and before the attribute is read or assigned
(`state_list::QueueWatch`, `QueryEngineCore::settle_queues`). So what the
host appends to `q`, between turns or while a turn runs, is what the turn
places. When the turn or a live-control function assigns the queue afresh
(the epoch of `replaced_lists` moves on) or a resume restores it, `q` is let
go of with the items it holds, as the pin's old list, and the attribute reads
the engine's new queue. An item the state cannot hold makes `q` the held
value the turn refuses, as for any list. A snapshot and a re-arm read the
state the look brought up to date; a re-arm keeps `q` as the attribute
(`test_engine_surface_queue_alias.py`, against the pin).

The turn's placements out of the queues (`_inject_queue_into_history`,
`restore_queued_items`) read `q` again whether or not code of the host ran
since the last look, and place from it in the same hold of the GIL
(`QueryEngine::read_queues`, `state_list::read_queues`; on a worker of the
runtime the loop runs both): an item another OS thread of the host appended
before the placement read the queue is placed or left queued, as on the pin,
where the turn reads `engine._steer_queue` there
(`test_engine_surface_queue_threads.py`, against the pin, both turn paths).
The look after code of the host takes the lists in together with the
history's messages, in one hand-over to the loop (`history::look`). With
lists held, `inline_host_calls` is the plain turn's 14; on the
consumer-polled path a turn costs what it costs without them, on the
runtime's path it pays the loop's hand-overs of the looks (`turn ... live
queues` rows of `bench/components.py`).

**Objects of messages a turn took out.** `engine.history` keeps one Python
object per message it handed out (`EngineHistory`, keyed by allocation).
When a write of the history leaves a message out - a compaction, a rewrite
of the turn's, a resume, a write from Python - the history's `dropped`
number moves (`LiveHistory::dropped`, one compare of the shared prefix per
write), and the objects of messages no longer held are let go of: after a
write from Python at once, after one of the turn's before code of the host
runs next (the drive's `before_host`: a request the consumer takes, a call
made in the turn's poll, the step that gives the loop back) and after a
resume. A `weakref` to a message the compaction took out is dead after the
turn and `gc.collect()`, and so are the persisted marker's references to it,
as on the pin (`test_engine_surface_history_release.py`).

**A message the host reads every round.** A message nothing but itself holds
takes back what it handed out after its first look (`types::rest_message`), so
a host that reads one key of a message once leaves it as it was. One that is
read again after that is read every round (a wrapper of `build_context` that
filters the history by a metadata key): the history remembers the object
(`EngineHistory::rested`, by address) and keeps what the message handed out,
sealed while nothing of the host reaches it, instead of making the
dictionary and the fields again after every look. A look at such a message
(`Opened::print`) asks whether the metadata dictionary still has the shape
and the leaf objects it had when it was last found equal to what the history
holds (`types::model::DataPrint`: the same objects at the same places are the
same data), and compares values only when it does not. A change the host makes
reaches the engine as before, a nested one included: the object is unsealed
whenever the history hands it out, and the look finds the change. The memory
a kept message holds is what the pin's message holds (its objects), no more
than that: a message read once is taken back as before. The snapshot builds
its containers from the crate's message, so it never returns the ones the
host holds (`test_engine_surface_hot_metadata.py`,
`test_engine_surface_metadata_print.py`). A turn over a 1k history with such
a wrapper, against the same wrapper that does not read, is in the
`text turn host build_context` rows of `bench/components.py`.

A sealed message is proved unreachable when it is sealed, and the proof does
not know the collector: `gc.get_objects()` and `gc.get_referrers()` hand out
a message and its metadata dictionary without unsealing it, so a change made
to the dictionary found that way is not seen until the history hands the
message out again (silent difference 20 of [`native.md`](../native.md),
`test_engine_surface_hot_metadata.py`).

**A hand-over with nothing new.** `persist_history` compares the persisted
marker with the history without handing the host any message when the
engine's class reads both through the engine's own descriptors
(`EngineHistory::object_kept`, `history_marker::marker_object`), so a round
with nothing to hand over keeps every message nothing of the host reaches
passed by (a sealed message). A round that hands the store the history hands
it every message, as the pin does, and the next look reads each of them
again: the store may change any in place, and what it changes reaches the
engine (`test_engine_surface_stamped_history.py`).

A builtin `list` assigned to another of these attributes, a builtin `dict` put
into `profile_audit` and a builtin `dict` assigned to
`_last_request_manifest` are copied into the state: the pin's attribute
would be that object, so a change the host made to it afterwards would be the
engine's. The copy is announced with `protocore._rs.CopiedContainerWarning`
naming the attribute (`surface::unbuilt::warn_copied`), at the assignment;
what the engine handed out (a live list, a read-only row) is taken back
without one.

The weak references to the history the pin keeps (`_dispatched_history`,
`_persisted_history`, `_prompt_anchor`) read as `None` while the crate holds
none; a reference the native engine recorded is not handed out
(`UnbuiltError`), and only `None` is assigned to the state.

## The inventory test that reads source

`test_rearm_state_inventory.py::test_every_attached_attribute_is_classified`
reads the package's text, and `::test_every_constructor_attribute_is_classified`
reads `inspect.getsource(QueryEngine.__init__)`; neither can run on a native
class. Their property is asked of the native engine by
`crates/protocore/tests/engine_surface_rearm_inventory.rs`: the state is
destructured field by field (a new field does not compile until it is
classified), a re-arm keeps exactly the preserved fields and starts every
other over, and what other modules attach (`EngineSlots`) is dropped with the
stop flag. Every attribute of the pin's `_RESET_ON_REARM` (recorded as
`reset_on_rearm` in `export/gate/golden/engine_inventory.json`) is mapped by
name to its native home - a state field the re-arm starts over, a field of
`per_turn`, a module's slot type, or what the engine's re-arm resets beside
the state (the stop flag, the binding's current turn task and held values,
`test_engine_surface_rearm_reset.py`) - and the mapping is held both ways: a
pin attribute without a home, a home that is kept, or a started-over field
that is nobody's home (and not named as native) fails by name. Both nodes fail on the wheel (there is no source to read), so
they are native exceptions of this area
(`export/gate/native_exceptions.d/engine-surface.toml`) with that file's
tests as their substitutes; a source-shape exception would answer only a
pass. The full rearm inventory (the pin's ~150 constructor attributes and
`rearm()` itself) comes with the rest of the engine's state; areas publish
their share of it as slots.

## Files

Every file this area owns matches a pattern of `export/owners.d/engine-surface.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/engine-surface.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/engine-surface.toml`, `export/gate/log_messages.d/engine-surface.toml`,
`export/gate/gate.d/engine-surface.toml` (its checks) and `export/facade/native.d/engine-surface.toml` (the
names the extension builds for its modules). The binding's own tests:
`crates/protocore-py/tests/test_engine_surface_object.py`.
