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

Measured by the upstream step of `scripts/gate.sh` on `486b5705`, against
the pin `0e80b0c` (2.0.0b1): of the 4 952 nodes of the upstream suite, the wheel
**passes 4 916** (including the 139 the reference skips and the wheel must run),
29 are `source_shape` (they read the pin's source text; each is named in
`export/source_shape_exceptions.toml`, and every one has a substitute that checks
the same property on the crate or the installed package), 7 fail as **excepted** (a native exception with a substitute test,
whose `expect` is in the failure), none reaches a stand-in (`stub`), and **0 are open**. The reference itself passes
4 813 and skips 139. Every one of the 963 nodes that run a turn passes on the
native engine (`native_path`). The 36 nodes that do not pass as written are
the classes of "Deviations from the pin that are accepted" below and of the
gate's exceptions ([`native/gate.md`](native/gate.md)).

| | native |
|---|---|
| data and values | contracts (core, stores), `types` (models, dataclasses), constants and `LoopConstants`, JSON helpers, token estimates, budgets, events, prompts and templates, snapshots and their migration |
| context | window, compaction (all tiers, the proactive pass, session compaction) and request building, the context manager, wire format |
| tools and hooks | registry, retrieval, surface, deferral, the built-in and memory tools, hooks, safety, ingress, the in-memory adapters |
| providers | pure providers, the provider chain, the native OpenAI-compatible provider ([`native/native-provider.md`](native/native-provider.md)), adapters of host objects to the ports |
| the turn | the loop (`runtime/query`): text turns and turns with tools, the stream with every kind of delta, dispatch, terminal handling, recovery after failures, the turn policies; resume from a snapshot (`from_snapshot`, background, skills, live control) |
| the bridge | one tokio runtime per process; host calls run in the task that consumes the turn ([`native/bridge.md`](native/bridge.md)) |
| around the turn | `bench/` (turn, loop lag, snapshot, memory; all four owner targets pass), the gate and its scanners, CI |

The bench empties the collector (`gc.collect()`) before every measured call and
outside its timing, as `timeit` keeps the collector out: a sample is the cost of
the call, not of a full collection the process's earlier allocations happened to
trigger inside it. The cost of a full collection is measured on its own, beside
the pin's (`gc full collect h=3000` and `gc tracked objects h=3000` in
`bench/components.py`), and the objects `import protocore` leaves for the
collector are held under a ceiling by the binding's tests.

From Python 3.13 the collector is incremental, and the repeated snapshot is
judged in two parts (`snapshot_incremental_gc` in `bench/baseline.json`).
A snapshot of 3 000 messages returns 18 036 new dicts and lists, every one of
them part of what the pin returns, so the call passes the young generation's
2 000 allocations and starts a collection inside itself. One step of it over
the old generation costs about 4 ms whatever the call allocated: on 3.14.3
2 100 empty dicts start the same one collection at 3.9 ms, the snapshot's own
containers bring it to about 6 ms. The wheel's call takes 2.3 ms without the
collection and 7.8-8.6 ms with it; the pin's takes 27-30 ms on the same
interpreter (on 3.12: 2.8 ms against 20.6 ms). Holding the whole call to 5 ms
there would mean returning fewer objects than the pin does. So on 3.13 and
later the call's own cost, measured in a series of its own with the collector
held off around the measured call only, stays within the old 5 ms, and the
whole call, collector and all, within a third of the pin's measured in the
same run on the same interpreter. The verdict line shows the whole call, the
call without a collection, the collections per call and the pin's time.
Before 3.13 the 5 ms of the whole call stands as it was.

Short turns of a Python provider run 50 at a time (500 turns, 200 characters,
no tool) take the same time on the wheel as on the pin: both are bound by
the one thread of the event loop, which runs the host's provider and the
native turn in turn. On a loaded 16-core host, measured interleaved with the
pin after the same serial turns with tools, the wheel's median over three
runs was x0.88 to x1.02 of the pin's in one series and x0.92 to x1.11 in
another; the spread of the pin against itself between series is as wide
(0.73 to 0.86 s). No part of the wheel's turn is slower than the pin's
there: the Python calls of a turn are the same whatever ran before it
(1.56 million calls in 1500 turns, with or without earlier turns that
logged), and the collector does a quarter of the pin's work. "Strictly not
slower" cannot be shown on this host beyond that spread.

What does not exist natively: no name of the pin - `protocore._rs.unbuilt_names()`
is empty once every module is imported (a name not built would be importable and
raise `UnbuiltError` on use, never answer with something else). A turn runs on
worker threads of the runtime and a worker never takes the GIL (asserted by the
binding's tests with the `count-gil` counter); what the turn needs from Python
objects, it asks of the task that consumes the turn.

Per area, passed of the nodes its files hold, and what is left in each, are on
the area's page under [`native/`](native/).

What the drop-in owes `import protocore`, the compatibility lane for plain
Python collaborators and the ABI are in [`substitution.md`](substitution.md).
How to move a host over and back: [`migration.md`](migration.md).

## What the host sees when a call goes wrong

These are not deviations: they are what the wheel does where the pin's behaviour
is a Python exception, a memory rule or a message, and each has a test.

- **A panic of native code is a `RuntimeError`.** A Rust panic reaches Python as
  `pyo3_runtime.PanicException`, which the module makes a subclass of
  `RuntimeError`; its text ends with the place of the panic
  (`panicked at file:line:col`). It is caught by `except Exception`, at a method, a
  getter, a slot such as `__getitem__`, a function and a turn alike. A turn that
  panics ends with it; the loop, the runtime's workers and the process keep serving
  ([`native/integration.md`](native/integration.md), "Panics"). A panic inside a
  garbage-collection traversal aborts the process; the traversals have no
  `unwrap` or indexing.
- **Engines are collected by the cyclic garbage collector.** The engine and the
  classes that hold Python objects (providers, tools, dispatchers, registries, the
  event bus, the context manager, the history, the policies, the json classes: 76
  classes) report what they hold, so a cycle through the engine's ports is
  collected, with the same memory as the pin (200 engines in a loop: +0 MiB).
  An engine under a running turn is not collected. Classes that hold only caches or
  values with no way back to an engine are not traversed
  (`crates/protocore-py/src/gc.rs`).
- **`ValidationError` of a native model is split by field.** The constructor,
  `model_validate` and `model_validate_json` raise the pin's `ValidationError`
  with one error per field (`missing`, `extra_forbidden`, `string_type`, ... with
  `loc`, `input`, `ctx`, `url`), in the pin's order; a host that builds an HTTP 422
  from `errors()` sees the same. Where the input is refused, a Pydantic mirror of the
  model words the refusal; a valid input never builds it. The generator test
  compares the answers of every model of the pin.
- **`TypeError` for wrong arguments** is raised before the call acts, with the type
  and, where the call takes the pin's signature, the text of the interpreter. The
  places where PyO3 words the text itself are deviation 11 below.

## Deviations from the pin that are accepted

A deviation is *accepted* when it cannot be removed without giving up what the
native turn exists for, or the owner decided it; every other difference from
the pin is a defect to close. This list holds only loud ones: the difference
shows itself at the call that meets it (`UnbuiltError`, `TypeError`,
`ValueError`, a `CopiedContainerWarning` naming the attribute), and each item
says why it is not removed. A difference the host is not told about at the
call - an order, a thread, a type of a value, a moment - is not here, even
when it is part of the same mechanism: every one of those is in the next
section, "Silent differences the owner decides on". Both are detailed in the
page of the area that has them under "Known differences".

1. *Fixed since `14acf136`* (a refused write of a failed attempt's partial):
   see "Fixed since `14acf136`" below.
2. **Replacing a part the native turn calls directly is refused, not ignored.**
   A method replaced on the instance or the class of an engine's
   `ContextManager` other than its compaction and its `build_context`
   (`force_compaction`, `run_compaction`, `has_proactive_work`,
   `build_context` replaced, a tier of the manager's
   module replaced, `correctness_bind.fire_lifecycle` or
   `request_budget.estimate_request_prompt_tokens` replaced: the turn goes
   through the host's object, settled once when the turn opens, and never
   leaves the crate otherwise), a latch a host assigns after the engine took
   it: `UnbuiltError` at the assignment, or at the opening of the next turn.
   The engine's `needs_compaction` / `needs_emergency_compaction` set on the
   instance are called; `None` there is refused. A compaction pass through
   the host's manager in a run with a request manifest sink is refused (the
   summariser's requests would be the manager's to record). A
   `ToolDispatcher` at `engine._tool_dispatcher` that defines
   `_apply_consecutive_error_cap` or `_error_signature` (on the instance or a
   class of its MRO) is refused at the assignment, or at the next
   application of the cap when it is defined later. A host that replaced
   `correctness_bind.lifecycle_registry` has its turns refused when they
   open (a direct `fire_lifecycle` call does call it). Why not removed: the turn calls these parts as Rust; reaching
   a replacement would put a call into Python on every round of every turn.
   Tests that patch module functions the crate calls itself are *native
   exceptions* with a substitute test in the crate or the binding
   (`export/gate/native_exceptions.d/`, 10 nodes, ceiling 1 % of the suite);
   the gate holds each to the text it fails with. Open: `needs_compaction = None`.
   The in-memory adapters of `protocore.tests_support` are the pin's Python
   and are called as the pin calls them; a method replaced on the class of
   one of their private native twins (`protocore._rs._testing`) refuses the
   turn.
3. **Values a snapshot cannot carry.** Each difference of a snapshot from
   the pin's is loud: a float outside the finite set, an integer beyond
   `i64` or a value the pin's schema does not take raises `TypeError`,
   `OverflowError` or `SnapshotError` naming the field
   ([`native/snapshot.md`](native/snapshot.md)). Why not removed: the
   snapshot is the crate's typed value, which has no place for them.
4. **A replaced tier of the context manager that returns is not carried.**
   The pass works on its own copy of the history, state and ledger. A module
   function the pin's tests replace (`run_tier1_truncation`, `run_floor`, ...)
   that *raises* is carried in full, as the pin takes a tier's error; one that
   *returns* ends the pass with `UnbuiltError` naming the function
   ([`native/context-manager.md`](native/context-manager.md)). Why not
   removed: what such a function returns is the pin's Python state, which the
   native pass does not hold.
5. **A test that reads the source of `query._dispatch_tool`.**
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
6. **The pin's inventory tests that read the engine's Python source.**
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
7. **What an engine's typed state cannot share with the host's objects**
   ([`native/engine-surface.md`](native/engine-surface.md), "Live lists").
   The engine keeps its continuity as typed values; the objects the host is
   handed stand for them without a second copy where the object is one of
   the facade's own classes - the `CompactCheckpoint` assigned or read (one
   `SharedCheckpoint`, its `file_op_facts` a live list), a `UsageRow`,
   `Lane`, `Span` or `IntentRecord` a list holds, the list attributes until
   another list is assigned. Where it cannot, it says so:
   - a `dict` or `list` *inside* a value the engine holds - a row of
     `profile_audit`, `Span.attributes`, `IntentRecord.reserved_result_ids`,
     `_last_request_manifest` - reads as a read-only copy, and a change in
     place raises `UnbuiltError` naming it; a changed copy assigned is
     written. (The turn replaces the manifest with every request, so no view
     of it could be the pin's dict either.)
   - a builtin `list` or `dict` the caller *keeps* and hands to the engine
     (`engine.profile_audit = rows`, any list attribute given a builtin list
     that a variable or another object still refers to, such a dict put into
     `profile_audit` or assigned to `_last_request_manifest`) is copied into
     the typed state, and the copy is announced: the assignment raises a
     `protocore._rs.CopiedContainerWarning` naming the attribute. On the pin
     the attribute would be that very object, so `rows.append(x)` afterwards
     would be the engine's; here it is not. The live-control queues are not
     concerned: a list assigned to `engine._steer_queue` or
     `engine._follow_up_queue` is the queue, as on the pin (deviation 7 of
     the next section is gone for them). A temporary - `engine.open_intents
     = [*intents, item]`, `engine.x = list(...)`, a row written in the call
     that hands it over - is taken silently, since nothing can change it
     afterwards: the warning is decided by the container's reference count at
     the assignment, and from 3.14 on, where the interpreter may borrow a
     variable's reference for the operand, by the interpreter's own test of a
     temporary on the calling frame's stack. The pin's suite with the warning
     made an error fails no node it does not fail without. What the engine
     hands out - its live lists, the read-only copies of its rows - is taken
     back without a warning. Why not removed: keeping the host's object as the
     attribute means a second, untyped copy of the state the turn reads,
     synced on every read of the turn (a builtin container cannot be watched
     for a change), which is what the native state exists to avoid.
   - an `IntentRecord` another engine's `open_intents` holds is refused
     (`UnbuiltError`) instead of being shared: each engine's turn changes
     its records natively, and two typed copies would part.
   - a value the native state cannot hold, assigned to a list attribute or a
     slot, is refused with `UnbuiltError` naming the slot, not stored.
8. **`InMemoryBlobStore._store` and `InMemoryEventStream._streams`** are
   read-only mappings over the native adapters; a write raises `TypeError`
   instead of reaching the store. Why not removed: the adapters' contents are
   the crate's, read by the turn without the GIL.
9. **`next_` of an around handler awaited from another task.** The pin runs
   the wrapped call in the task that awaits `next_`; here the turn's
   consumer is inside the handler and cannot make the call for another
   task. Such an await - `asyncio.create_task(next_(ctx))` in an async
   handler, `asyncio.ensure_future(next_(ctx))` returned by a sync one -
   raises `UnbuiltError` at its first step instead of waiting for ever
   ([`native/bridge.md`](native/bridge.md), "A call of the host that waits
   for the turn").
10. **A native model is not a `pydantic.BaseModel`.** `isinstance(m,
    pydantic.BaseModel)` and `issubclass(Message, pydantic.BaseModel)` are
    `False`, the class has no `__pydantic_fields__`, `__pydantic_core_schema__`
    or the version 1 methods (`.dict()`, `.json()`, `.copy()`, `parse_obj`),
    and its MRO has no `BaseModel`. It is loud: code that asks gets `False`
    or an `AttributeError`, never a wrong value
    (`crates/protocore-py/tests/test_types_pydantic_boundary.py::test_a_native_model_is_not_a_pydantic_basemodel`).
    Everything Pydantic itself does with a model works without it: a field of
    a host model typed with a native class validates, dumps with the host's
    `include`/`exclude`/`exclude_none`/`exclude_defaults`/`by_alias`/`mode`
    and writes its `$defs` into the host's schema; a native value in `Any`,
    `dict[str, Any]` or `Event.payload` serialises (the class carries
    `__pydantic_serializer__`); `vars()` reads every field.
    Recipe for a host that branches on the type: test
    `hasattr(type(x), "__pydantic_serializer__")` (true for a Pydantic model
    and a native one) instead of `isinstance(x, BaseModel)`, and dump with
    `x.model_dump(...)` or `pydantic_core.to_jsonable_python(x)`, which both
    take either. Why not removed: a native class cannot subclass `BaseModel` -
    `class X(Message, BaseModel)` raises `TypeError: multiple bases have
    instance lay-out conflict` (the native value is the instance layout) - and
    Pydantic 2.13 refuses virtual subclasses (`ModelMetaclass.register` warns
    and `__instancecheck__` is `type.__instancecheck__`). The one remaining
    way is a Python `BaseModel` that holds the native value: measured on the
    same host, `Message(**ok)` takes 4.2 µs native, 5.2 µs on the pin and
    6.7 µs for such a wrapper that validates nothing itself (+60 % over the
    native constructor, slower than the pin), every instance carries a second
    object and Pydantic's dictionaries, and every place the crate takes a
    `Message` from Python would have to unwrap it - against the target that
    `Model(**ok)` be no slower than before.
11. **The text of a `TypeError` for wrong arguments of a native method that
    PyO3 binds.** The exception and its type are the pin's on every bad call
    of every native public callable (2 487 calls of 617 callables, held by
    `crates/protocore-py/tests/test_types_call_error_type.py` against the
    pin), and the error is raised before the method does anything. Where the
    native method binds its arguments by the pin's signature (the
    constructors and methods a host calls with keywords: `TokenUsage.add`,
    `ToolDispatcher` and `super().__init__` of a subclass of it,
    `restore_deadline_clock`, `TokenBudgets`, the native dataclasses, the
    memory tools, ...) the text is the interpreter's too. Elsewhere PyO3
    writes it (911 of the 2 487 texts on 3.12, of 431 callables): a constructor is named
    `X.__new__()` where the pin names `X.__init__()`, `self` is not counted
    (`takes 0 positional arguments but 1 was given` where the pin has
    `takes 1 positional argument but 2 were given`), "positional arguments"
    stays plural for one, the keyword-only arguments given with too many
    positional ones are not named, too many positional arguments are
    reported before an unknown keyword - so in 393 texts the name of the
    argument the pin's text names (`'zz'` of `got an unexpected keyword
    argument 'zz'`) is not in PyO3's - and 3.13's "Did you mean" is missing.
    Recipe for a host: catch the `TypeError` and do not parse its text.
    Why not removed: PyO3 writes the text inside its generated argument
    parser, which has no hook; binding all of them by hand would add a
    signature check to every successful call, and a patched PyO3 was
    declined for the cost of keeping the dependency up to date.
12. **`type()` of an engine's live set is the extension's class.** The set
    attributes of the engine (`_pending_reads_satisfied`,
    `_pending_reads_abandoned`, `_longfile_truncated_paths`,
    `_mid_chunked_write_paths`, `_circuit_broken_tools`,
    `_circuit_breaker_notified_tools`) are live sets over the turn's state:
    `isinstance(x, set)` is true (`x.__class__` is `set`), every operation
    and method of a `set` answers as one, a change in place (`add`, `|=`,
    `discard`, the `*_update` methods) is the engine's, and a copy, a pickle
    or `set(x)` is a plain `set`. `type(x)` is `protocore._rs._EngineStateSet`,
    so `type(x) is set` is `False` - loud to the code that asks, never a
    wrong member
    (`crates/protocore-py/tests/test_terminal_live_sets.py::test_type_of_a_live_set_is_the_extension_s_class`).
    Recipe for a host: test `isinstance(x, set)` or
    `isinstance(x, collections.abc.Set)` instead of `type(x) is set`, and pass
    `set(x)` where a function wants a builtin `set` by its type (a C
    function checking `PySet_CheckExact`, a `functools.singledispatch` on
    `type(x)`). Why not removed: a builtin `set` cannot be watched - its
    methods and operators change it through the interpreter's C slots, which
    call no Python code the engine could hook - so a real `set` handed out
    would be either a copy (a change in place lost: a silent difference worse
    than this one) or the state itself, which the turn would then have to read
    back from Python at every round it consults it (the pending reads, the
    breaker, the long-file guard are read on every tool round), against the
    rule that a round makes no call into the host. A setter or an explicit
    write method would keep a real `set` only for reading and break the pin's
    own code, which changes these sets in place (`engine._circuit_broken_tools
    .add(name)`).
13. **Snapshot counters past `±(2**53 - 1)`, and a snapshot past the input
    budget of a resume.** `resume_from_snapshot` refuses with `ValueError`,
    naming the field, a counter the pin would resume and count on in a
    Python integer, and a converted field nested deeper than 256 levels or
    a snapshot of more than 2^24 values or 2^28 characters of text
    (`PROTOCORE_SNAPSHOT_MAX_DEPTH`, `_MAX_VALUES`, `_MAX_TEXT`); nothing
    changed. Where the pin's own model refuses the value for its depth - a
    `history` item (`Message`: metadata and arguments nested past 200
    levels) or the `run_cause` - the exception is that model's
    `ValidationError`, as the pin's, at any depth
    (`test_resume_deep_validation.py`); the budget's `ValueError` is for the
    rest (a `usage`, a `compaction`, a `history` the model takes). The budget is spent before anything is copied for it: the
    top-level keys (unknown ones too) before the migration copies them, an
    older payload before the upcasters rebuild it, a container's length
    before its items are read. Fields that are not the payload's are
    ignored unread, as on the pin ([`native/resume.md`](native/resume.md)). Why not removed: the engine
    counts in `i64`, and the range is the one in which no step of a resumed
    run can overflow; the budget is what keeps a snapshot from an untrusted
    store from exhausting the stack or the memory of the conversion.
14. **Body limits of the native provider.** `NativeOpenAICompatibleProvider`
    stops reading a response past `HttpOptions.max_response_bytes`,
    `max_error_body_bytes` or `max_sse_event_bytes` (64 MiB, 1 MiB, 16 MiB)
    with an `LLMProviderError` naming the limit, where `httpx` reads any size
    ([`native/native-provider.md`](native/native-provider.md)); a host's
    client (`client=`) is held to them as it reads, a compressed body
    inflated a bounded piece at a time - every encoding `httpx` decodes and
    every chain of them (`gzip, br`), each stage bounded; an encoding `httpx`
    decodes that no bounded decoder can (`br` without `brotli`'s bounded
    output, `zstd` before Python 3.14) is refused with `httpx.DecodingError`
    naming it, where `httpx` inflates each piece whole; one `httpx` does not
    decode reaches the caller as it came, as with `httpx`. A refusal is read
    to its head and classified by its status. Why not
    removed: a body without end would otherwise grow the process's memory
    until the transfer ends.
15. **`type()` of an engine's `compaction_state` collections is the view's
    class.** `engine.compaction_state.summarised_turn_ids`,
    `.blob_refs_created` and `.failed_anchor_keys` (the pin's `set`, `list`
    and `dict`) are live views over the engine's state: `isinstance(x, set)`,
    `isinstance(x, list)`, `isinstance(x, dict)` are true (`x.__class__` is
    the builtin), every method and operator of the builtin answers as one
    (a new plain object for `|`, `+`, `copy()`; the engine's state written
    for `add`, `|=`, `append`, `+=`, `sort`, `x[k] = v`, `popitem`, ...), and
    a copy or a pickle is the plain builtin. `type(x)` is the view's class
    (`_EngineSummarisedIds`, `_EngineBlobRefs`, `_EngineFailedAnchors`), so
    `type(x) is list` is `False` and the C encoder of `json`, which checks
    the type itself, refuses `json.dumps(engine.compaction_state.blob_refs_created)`
    with a `TypeError` where the pin writes the list - loud, never another
    value (`crates/protocore-py/tests/test_ctx_compaction_state_views.py`:
    every other answer is the pin's, these two the only difference). Recipe for
    a host: `list(x)`, `dict(x)`, `set(x)` where a function wants the builtin
    by its type (`json.dumps`, a `functools.singledispatch` on `type(x)`, a C
    function checking `PyList_Check`). Why not removed: as for 12 - a
    builtin `list` or `dict` (or a subclass of one, whose storage C code
    reads past the methods) changes through the interpreter's C slots, which
    the engine cannot follow, so it would be a copy (a change in place lost)
    or the state itself, read back from Python at every compaction pass.

16. **Counts past `±(2**53 - 1)` from a provider or a host.** The engine
    counts in `i64` where the pin counts in Python integers. A usage count a
    reply states past `2**53 - 1` (I-JSON) is an `LLMProviderError` of the
    native provider (`server_error`, as a reply that is not JSON), in the
    JSON and the stream path alike; a usage count a host's provider yields
    past it ends the attempt with `OverflowError`; a counter the host writes
    (`engine.turn_count`, `engine._tool_call_ledger_seq`,
    `engine.total_usage.input_tokens`, `engine.compaction_state.retry_count`,
    the precondition, retry, backoff, chain and epoch counters, ...) past it
    is a `ValueError` at the write, naming the attribute, and nothing
    changed (the attribute reads what it read before; a value that is not an
    integer is still held, as the pin's attribute takes any object). A run's
    usage counter is held to the same `2**53 - 1` (`OverflowError` past it),
    so every counter a run reaches is one a snapshot carries and a resume
    takes back (deviation 13), and any sum of two counters is exact. Within
    the range every answer is the pin's
    (`test_native_provider_usage_range.py`, `test_engine_surface_counter_range.py`,
    `stream::tests::usage_counts_at_the_edges_are_read_or_refused_never_overflow`).
    Why not removed: an `i64` that a later sum overflows is a panic
    (`overflow-checks` is on in release), and counting in big integers would
    put every counter of the turn's state behind an allocation.
17. **A regular-expression search the engine gives up on.** A pattern with
    a look-around or a backreference (`\b`, `\B` and `$` among them) runs in
    `fancy-regex`'s backtracking machine with a budget of
    `pyre::STEPS_PER_BYTE` (16) steps for each byte of the text and never
    fewer than `pyre::BACKTRACK_LIMIT` (2^21): a search linear in the text
    is always read to its end, and one that backtracks without end gives up.
    Python's `re` has no budget and keeps going. A search given up is never
    a made-up "no match": for `compaction_mask_keep_reads_pattern` the
    record searched is kept - its call's output is not masked, the side a
    mask that cannot tell takes - with a WARNING
    `DIAG compaction.keep_reads_gave_up` naming the call, and every other
    record is read as on the pin (the tier goes on; a give-up depends on
    the record, not the pattern; a pattern the engine cannot read is the
    `re.error` the compaction raises, as on the pin); for a hook's `$regex`
    it is taken as a match - the conservative, serial way - with a WARNING
    `DIAG query.hook_matcher.regex_gave_up`; for the crate's own patterns
    (narration, carrier, ledger, provider failures, ...), each linear in the
    text, it cannot happen on a text the engine holds and would be an ERROR
    naming the pattern. A translation that spells out past
    `pyre::MAX_TRANSLATED_BYTES` (16 MiB of classes and case foldings) is
    refused before it compiles, as a pattern `pyre` does not read, and a
    search whose budget's engine cannot be built is a give-up, never a
    search at a smaller budget (`tools_pyre_limits.rs`,
    `ctx_keep_reads_give_up.rs`, `test_ctx_keep_reads_give_up.py`). Why not removed: without a budget a host's
    pattern could hold a worker of the runtime for as long as `re` would
    hold the interpreter, with no way to stop it.

18. *Moved to the silent differences* (the wheel's hook in `gc.callbacks`):
    silent difference 16 below. Nothing refuses at the call for it.
19. *Moved to the silent differences* (the moment a provider's stream is
    closed): silent difference 15 below. Nothing refuses at the call for it.
20. *Removed* (a `ContextBundle` from a host's `build_context` with other
    budgets): the request's output budget is sized from the bundle's
    `budgets.max_context`, as on the pin. Nothing refuses at the call for it.
21. **A private step of a pin class that its native class never calls is
    refused where a host would redefine it.** The pin's `ToolDispatcher`
    calls `self._post_tool_use`, its `HookManager` `self._call`, its turn
    policies `self._recover` and the like, a pin model the validators its
    class body names; the native class runs its own translation and never
    looks the name up. 134 such names of 48 classes (the list, with the
    reason for each class, is `export/gate/member_parity.toml`, and the
    table the wheel enforces is `protocore._rs.unbuilt_steps()`): a subclass
    that defines one fails with `UnbuiltError` naming the step when its class
    statement runs. That is when the class is defined, not when it is first
    used: a host module that declares such a subclass at its top level fails
    to import, with the `UnbuiltError` raised from the class statement, even
    if nothing ever builds an instance of the class. An instance of a class
    whose objects carry a dictionary (`ToolDispatcher`, `ContextManager`,
    `ListProviderChain`, `ContextWindowResolver`) refuses every name of every
    row of its class when it is assigned (the chain and the resolver have a
    row of steps and a row of state; both refuse), in the class's own native
    `__setattr__`, which costs an assignment no Python frame; the classes that
    cannot be subclassed and whose objects have no dictionary
    (`TokenEstimator`, `Ledger`, `TurnPolicyRegistry`, `TerminalNudgePolicy`,
    ...) refuse it as any such class does. The private state the pin's
    objects keep in attributes (`ContextManager._token_estimator`,
    `ListProviderChain._index`, ...) is refused the same way. A step assigned
    on the class object itself (`ToolDispatcher._fail = f`) is not seen. Why
    not removed: calling into Python for each step would put a call into the
    interpreter on every tool call, hook and request; the gate check
    `member_parity` holds every pin name not built to this list, fails on a
    new one, and tries each refusal: a subclass defining every name of the
    table, and a write of every name of a row for objects onto an object it
    builds.

    Each name was checked for whether it can be called or honestly supported
    (the pin's signatures read with `inspect` on the pinned checkout,
    `export/gate/member_parity.toml` and the crate searched for a function of
    the same name), and what each group measures:

    | Group | Names | Can the native class call it? |
    |---|---|---|
    | Validators and hooks of a pin model (`Message._validate_blocks`, `ToolResult._cap_images`, ...) | 53 | No. A native model validates in Rust; a host's redefinition has to *replace* the pin's validator of that name, which the crate cannot switch off per class, and calling one would put a Python frame into the construction of every message (the construction is a few microseconds; `inline_host_calls` of a turn is 14). |
    | State the pin's object keeps in an attribute (`ListProviderChain._index`, `ToolRegistry._tools`, ...) | 28 | No. Not callable: the value lives in the crate (a lock, a table of rungs, an `Arc`), and an attribute would be a copy that nothing reads. |
    | Steps of a turn policy (`ProviderFailurePolicy._recover`, `OutputCapRecoveryPolicy._cut_mid_call`, ...) | 23 | No. 20 are async generators of `TurnEvent`s over a `TurnContext` (the pin's loop is composed of them); the native turn is a state machine in the crate, whose steps do not have these boundaries, so a host's override would have nothing to be called in place of. |
    | Steps of `ToolDispatcher`, `HookManager`, `ContextManager`, `ToolRegistry`, `ListProviderChain`, `ContextWindowResolver`, `OrderedHistoryPersister`, `ConstantGroup` | 30 | No. 13 are coroutines taking the pin's private objects (`LifecycleRegistration`, `ChainRung`, `HistoryDelta`, `FoundWindow`, ...) which the wheel has no class for; the rest take `ToolContext` and read the run's state, which the crate holds as typed state (`_record_tool_error`, `_track_*_streak`). |

    The step is refused where the class is defined, which is when it can be
    refused for every host; none of the 134 can be supported without
    restructuring the crate on the pin's private seams.

22. **What Pydantic's class-level names cannot do on a native model.** Every
    native model answers `model_rebuild`, `model_computed_fields`,
    `model_post_init`, `model_validate_strings`, `model_parametrized_name`
    and the version 1 names (`dict`, `json`, `copy`, `parse_obj`,
    `parse_raw`, `parse_file`, `from_orm`, `construct`, `schema`,
    `schema_json`, `validate`, `update_forward_refs`) as the installed
    Pydantic does, with its deprecation warnings
    ([`native/types.md`](native/types.md)). A default a
    `model_rebuild(force=True)` made the class's is what its constructors
    fill in, what its schema states, what a dump with `exclude_defaults=True`
    measures the class's own fields against (a host field - an object the
    crate cannot hold - against the class's own copy of the field, not the
    native class's), what a model nested in it is measured against as the
    dumped class's schema holds it (the nested defaults as they were when the
    dumped class was made or rebuilt, so a rebuild of the nested class alone
    is not seen by the container), and what a subclass made afterwards
    inherits (a subclass made before keeps the default it was made with), as
    on the pin. A `model_post_init` a subclass defines is called where
    Pydantic calls it, with the call's `context`, on a subclass of
    `ConstantGroup` too (`test_types_defaults_nested.py`,
    `test_types_custom_init.py`). Refused with `UnbuiltError`:
    `copy(include=..., exclude=...)` (Pydantic's copy leaves a declared field
    out of the instance, which a native model cannot);
    `model_validate_strings` with `strict` or `extra`; a
    `model_rebuild(force=True)` that changes a default of a model whose
    constructor is not the model base's (`ConstantGroup`);
    `ConstantGroup.model_construct` of a value of another type or without a
    required field (the pin's holds it unvalidated). Why not removed: each
    needs a native model to hold what its typed value has no place for, or a
    constructor the crate does not route through Python.
    A dump nesting a model whose class a rebuild changed a default of in a
    container three levels deep, rebuilt out of order, is measured with the
    nested defaults of the dumped class's last rebuild, not with those of the
    intermediate class's: Pydantic embeds each level's schema when that
    level was made, and the wheel keeps one table of nested defaults per
    class (a case that needs three classes rebuilt against the order of
    their nesting; not met by a test of the pin).

23. **A parked wait whose expiry does not fit in 64 bits.** The pin computes
    `created_at_ms + pending_interrupt_ttl_seconds * 1000` on Python ints and
    parks the interrupt with whatever that is. A parked interrupt of the
    crate holds its expiry in 64 bits, so `mark_pending_approval`,
    `mark_awaiting_answer` and a wait the turn parks refuse with
    `UnbuiltError` when the sum does not fit, rather than wrap or clamp it;
    `engine._interrupt_expiry_ms(created_at_ms)` itself answers as the pin's,
    on Python ints. Why not removed: a time to live of more than 290 million
    years has no use, and holding an unbounded integer in every interrupt
    would cost each one a Python object.
24. *Removed* (a seed's masked form that does not validate, met inside a
    native turn): the turn raises `Message.model_validate`'s own
    `ValidationError` with the pin's text, as the binding's functions, tier 1
    and a host manager's pass do. Nothing refuses at the call for it.
25. **A subclass with an `__init__` of its own: `self` is a stand-in until
    `super().__init__()`.** On the pin `BaseModel.__new__` makes an empty
    object, the class's `__init__` runs on it, and `super().__init__(**data)`
    validates `data` into it in place. A native model is built whole, by one
    call, and holds its fields in the crate's value, made once; so the body
    of such an `__init__` (the class's, or a Python base's) runs on a
    stand-in (`model/subclass.py`, `_Standin`) until that call, and on the
    built instance from it.

    *Before the call* the stand-in passes `isinstance` and `super()` as the
    class (`self.__class__`), answers the class's methods and attributes,
    refuses a field as an empty instance does (`AttributeError`, with the
    pin's words, `model_fields_set` and `model_extra` included), keeps what
    the body assigns and what `object.__setattr__` puts in its dictionary
    (`self.__dict__` is `{}` at first, and what is put there is dropped by
    the call, as on the pin), and has a class of its own, `type(self)`, that
    answers as the class does (its name, qualified name, module, attributes,
    call, `isinstance`, `issubclass` and `==`).

    *The call*, `super().__init__(**data)`, is the native model's
    (`_install_init`: the first class with an `__init__` of its own gives the
    native model an `__init__`, as the pin's `BaseModel` has, which does
    nothing for a native constructor and a class with none, and which is taken
    off again when the last such class is freed; no class's bases
    change, so `__bases__`, `__base__`, `__mro__` and `__subclasses__()` are
    the pin's, and a class with an `__init__` over an intermediate Python base
    reaches it). It validates `data` and builds the instance, calls
    `model_post_init` inside that call, and **hands the instance to the
    body**: the locals of every frame the call came from, from the call up to
    the `__init__` the constructor ran (`self` of the body, of a mixin's
    `__init__` between them, of a helper the body calls, however many frames
    deep the call is; a name the body bound to `self`, a closure over it),
    that held the stand-in hold the built instance. The frames are found
    from the call up to the frame that runs this stand-in's body (the
    stand-in holds it while the body runs, `_origin`: not the nearest
    `__init__` of a model on the stack, which may be another construction's,
    as when the call is made from the body of a class this body constructs).
    A call made on another thread (a body that starts one and waits for it) is
    given the frames of that thread and, found by that frame on the stack of
    the thread that waits, that thread's. Where no stack leads to it (a body
    that runs in a greenlet and a call made in another one: a greenlet's chain
    ends at its own top), the frames of the body keep the stand-in, which
    forwards, and a `RuntimeWarning` says the frames were not found. What the body does
    with `self` after the call is done to the object the constructor
    returns: `type(self) is Cls`, `weakref.ref(self)`, `WeakValueDictionary`,
    `id(self)`, `object.__setattr__`, `vars(self)`, `copy`, `deepcopy` and
    `pickle`, `isinstance`, `model_copy` (each asked of the pin and of the
    wheel on 3.12, 3.13, 3.14 and 3.15 by `test_types_custom_init_identity.py`,
    which also asks a call 300 frames deep and a call made on another thread).
    On CPython 3.12 the frame's locals are written back through
    `PyFrame_LocalsToFast`, reached through `ctypes`, which is loaded when
    the first such class is made, not by a construction: a Python without
    `ctypes` (a build without libffi) cannot give the body its instance, so
    the class is refused when it is made, with an `UnbuiltError` naming
    `ctypes`, and not built with a body whose `type(self) is Cls` is false and
    no word of it (3.13 and later write through the frame's locals view,
    which needs none; `test_types_custom_init_frames.py`). A frame that cannot
    be changed keeps the stand-in, which forwards, and a `RuntimeWarning`
    names the number of them. On 3.12 a frame is changed from a copy of its
    locals written back whole, so a frame of a thread that waits for the call,
    if it does not block but polls (`while t.is_alive(): sleep(...)`) and
    changes a local between the copy and the write-back, has the change
    replaced by the copy's value; the copy also keeps the locals of the frames
    it was made of until they are made again (a few frames of a worker thread
    up to its top). Both need a thread that waits by polling.

    Everything the pin's tests and the probe of `test_types_custom_init.py`
    ask is the pin's: the body runs before the validation (so it runs for an
    input that is refused, and its error comes from `super().__init__()`),
    positional arguments and keywords changed or renamed in the body reach
    the validation, the fields' validators run inside `super().__init__()`,
    the model's `after` validators run there and once more around
    `model_validate`, `model_validate_json` and the constructor of a subclass
    of such a class are the same (the context does not reach the body, as on
    the pin; the JSON text of `model_validate_json` is read by the pin's own
    reader, `pydantic_core.from_json`, so a text nested deeper than it
    reads, 200, or deeper than the interpreter's recursion limit is the pin's
    `ValidationError`, `json_invalid`, and not a `RecursionError`), and the signature of the class's `__init__` is its body's (it
    is wrapped, so `type.__call__` does not run the body a second time).

    What differs, measured, each loud unless said:

    - an `__init__` that returns without calling `super().__init__()`
      (`UnbuiltError`; the pin hands back an empty object, there is none to
      hand back);
    - `super().__init__()` called again, in the body or by hand on the built
      instance (`obj.__init__(**data)`), is accepted when `data` makes the
      same fields with the same values (compared with an instance built from
      it, which does not call `model_post_init`; the call then does), and
      refused with `UnbuiltError` when it makes other values (the pin
      validates them into the same object; the built one is not filled in
      twice);
    - before the call, `type(self) is Cls` is false (the stand-in's class is
      not the class), `weakref.ref(self)` raises `TypeError` (there is no
      object yet to refer to; a weak reference to the stand-in would die with
      the constructor, so none is made), `copy.copy(self)` and `pickle` raise
      `TypeError` (the pin copies an empty object), and the class of the
      stand-in has its own `__mro__`, `__bases__`, `__dict__` and
      `__subclasses__()`;
    - a reference to `self` taken before the call and kept outside the frames
      the call came from (put in a list, an attribute, a global, a frame on
      no stack, as a suspended generator's) is the stand-in, not the instance.
      It forwards every read, assignment, deletion, `==`, hash, iteration,
      `repr`, `copy`, `deepcopy` and `pickle` to the instance, and its
      `__dict__` is the instance's (`vars()`, and `object.__setattr__`, which
      the stand-in's class cannot see, write where the instance reads: a write
      made once the constructor has returned goes to the instance's own
      dictionary, which the stand-in shares from then on while a reference to
      it lives; one made after the call and before the body returns reaches
      the instance when the body returns, and `self` does not have it
      before: `AttributeError`), so it works as the instance does. **The
      later of two writes of one name does not always stand**: a name written
      through `self` (`self.__dict__[name] = ...`, `object.__setattr__(self,
      ...)`) and through such a reference in that window is given the
      instance's by the reference's write when the body returns, whichever
      came later (the pin has one object, the later write stands); neither
      dictionary says when a write was made. A name that is not a field and
      is in both is said (`RuntimeWarning` naming it, also when the reference's
      write was the later and the answer is the pin's); a field written
      through the reference is the reference's, as it was the later of that and
      the call's (`test_the_later_of_two_writes_of_a_name_through_self_and_a_kept_reference_is_not_told_and_said_so`); `is`, `type()`, `id()` and a weak reference to it are
      the stand-in's (`stored is made` is false;
      `test_a_write_through_a_kept_reference_reaches_the_instance`);
    - on CPython 3.12 `object.__setattr__(instance, ...)` raises `TypeError`
      for the instance of any native model, one built by a constructor of
      such a class included (the interpreter refuses it for a class with a
      `__setattr__` of its own in C; 3.13 and later accept it). It is not the
      stand-in's, and the pin's models accept it on every version.

    Why not removed: the native model holds its fields in a frozen, shared
    value that every read of every native model goes through (265 sites); an
    object that could be empty and filled by a later call would put a check on
    each of them. The path of the native classes is untouched until such a
    class is made (a `Message()` costs what it did), and then costs the call
    `type.__call__` makes of the native class's `__init__` after each of its
    constructors: one Python frame, which answers by comparing the class's
    `__init__` with itself, and the copy of the keywords the call carries. Measured
    on 3.12 and 3.14, best of 7 at a host load of 3-6: `Message(role, content)`
    1.25 µs alone, 1.40-1.44 with such a class made (0.14-0.17 µs; 0.23-0.26
    when the call also ran a second function and looked the class's dictionary
    up); with `metadata` 2.2 and 2.3-2.4 (0.19). The frame and the copy are
    what a Python `__init__` costs and cannot be taken off short of a Rust one;
    the `__init__` goes with the last class that needed it. A class with
    an `__init__` of its own pays one stand-in per construction (`Mine(role, content)`
    5.9-6.4 µs, as before). Nothing of
    the input is kept after the call, and nothing of the module holds the class
    (the tables of the module are attributes of the class), so a class made in a
    function is freed with its instances (`test_types_custom_init_memory.py`).

26. **A value nested 254 or more levels deep in a field the model holds as a
    document, and `copy.deepcopy` of a mirrored one near the interpreter's
    limit.** The pin keeps any depth in an `Any` or `dict[str, Any]` field its
    validators leave alone (they are `Message.metadata`, a tool result block's
    metadata, `ToolResult.ui_payload` and `Event.payload`, which refuse past 200
    levels by name, on both sides) and refuses only to write it as JSON from 256
    levels of a `dict[str, Any]` (`ValueError: Circular reference detected (depth
    exceeded)`, and `copy.deepcopy` from about 495, a `RecursionError`). A native
    model holds such a field in Rust, as a document of at most 256 containers
    (`pydantic::DOCUMENT_DEPTH`), so a value nested deeper than the document
    holds is a `ValidationError` at construction, `model_validate` and
    `model_copy(update=)`, `nested deeper than 256 levels - gave up at $.<path>`,
    where the pin constructs, dumps in python mode and copies it. Measured, from
    which nesting of the value (Python 3.12 and 3.14 alike; `test_types_nesting_limits.py`,
    `REFUSED_FROM`): `Message.reasoning_items` 254; a key the model does not
    declare (the pin ignores it), `Session.metadata`, `SubagentResult.metadata`,
    `ToolParameterSchema.properties`, `ToolResult.metadata` 255. Up to those
    depths every use of the model answers as the pin does, and a value written as
    JSON from 256 levels is the pin's refusal where the model writes it at all.
    A field the model also holds as the caller's own object (`ToolCall.arguments`,
    measured) takes any depth, writes as the pin does
    (255 levels, and from 256 the pin's `PydanticSerializationError`, `Error
    serializing to JSON: ValueError: Circular reference detected (depth
    exceeded)`), and gives up `copy.deepcopy` one or two levels later than the pin
    (`RecursionError`, measured from 495 or 496 levels on the pin and from 496
    or 497 on the wheel, by interpreter and by call). No depth ends the
    process through the wheel's own code: 10 000 and 100 000 containers are a
    named error from every way of using a model, in a thread with a stack of
    2 MiB too, and a document of 254 or 255 levels is held, copied, written
    and read back in a thread of 256 KiB (`test_types_nesting_stack.py`), in
    a release wheel and in a debug one (a debug frame is several times the
    size, and the same test runs on both), and on a thread of any size above
    that: a walk over a document runs on the stack it finds when that has
    `RED_ZONE` left (1.5 MiB in a debug build, where the whole of the deepest
    document takes about 830 KiB; 768 KiB in a release one, where it takes
    320 to 384 KiB), and on a heap segment below it.
    What does end a small thread is code the wheel does not call, or calls on
    a segment of its own:
    - the serializer of `pydantic_core` that writes `ToolCall.arguments` (the
      caller's own object) with `model_dump` and `model_dump_json` recurses on
      the thread's stack: in a thread of 256 KiB the deepest the pin survives
      is 169 levels (168 on 3.14; on 3.15 `model_dump_json` of the pin ends
      it from about 91 and `model_dump` from 149), the next level ends the
      thread, and a stack of 384 KiB takes 255 levels on 3.12 to 3.14, where
      a stack of 512 KiB does not take 255 levels of the pin's
      `model_dump_json` on 3.15 (1 MiB does). The wheel makes that call on a
      heap segment (`TypeAdapter.dump_python` under `exec::stack::deep`), so
      it writes 255 levels in 256 KiB on every version, and what it writes is
      what the pin writes on the first stack the pin lives on (the test asks
      the pin on `STACKS`, in turn). The words of the refusal past 255 levels
      are the library's, by its version (`Circular reference detected (depth
      exceeded)` in 2.46, `Maximum serialization depth exceeded` in 2.50),
      and the wheel's are the pin's on each;
    - the interpreter's own walk over a list the model holds, nested thousands
      of levels deep: on Python 3.13, whose limit on C recursion is a count and
      not the stack, `repr()` of a model with a list nested 10 000 deep in
      `ToolCall.arguments` ends a thread with a stack of 2 MiB, and in a thread
      of 256 KiB the freeing of such a list (`list_dealloc`) does from about
      5 350 levels. The interpreter fails there, not the wheel.

    Why not removed: a document in Rust has to be bounded, and holding the
    caller's object in these fields as well would make a read of them the
    object's own, a change to every model's
    `dict[str, Any]` that no depth over 254 is worth.

No longer a deviation, so as not to be looked for here: a bundle a host's
`build_context` returns with budgets other than the engine's rc's sizes the
request's output from them, and a turn without a replacement sizes it from
its manager's rc, as the pin does; a `ToolDispatcher`
the host puts at `engine._tool_dispatcher` is the one the turn dispatches
through ([`native/dispatch.md`](native/dispatch.md)); a replaced reactive
compaction pass is called with the pin's keywords only (`reactive=True`, no
`protect_tail_from_index`, `record_request` or `llm_tiers`);
`correctness_bind.fire_lifecycle` on an engine that is not the wheel's reads
it as the pin does; `build_llm_request(messages=[dict])` validates the dicts
into messages; a Python provider is handed the request over the turn's own
value, its messages the objects `engine.history` has for them; a subclass of
a native model made in a function names the function's local types in its
annotations, as a Pydantic model does; a native callable that binds its own
arguments refuses a bad call with the interpreter's error of the pin's
signature.

## Silent differences the owner decides on

Nothing the host calls is refused for these, so the host is not told: what
differs is an order, a thread, a type, a moment or the text of an error.
Each is the owner's to accept or to order removed; until then, a host that
depends on the pin's behaviour here gets the wheel's without a word.

1. **Visibility of engine state to concurrent code** (owner's decision;
   [`native/design.md`](native/design.md)). The native turn runs off the
   loop's thread whenever the task that consumes it is not inside a step of
   `turn.next()`, and from start to end on a history of
   `PROTOCORE_RT_INLINE_MAX_HISTORY` messages or more
   ([`native/bridge.md`](native/bridge.md), "Who polls a turn"); inside a step
   the consumer polls it on the loop's thread, and no other task of the loop
   runs meanwhile. It keeps each stretch the pin runs between two `await`s
   together: inputs under the engine lock, the ports called outside it, every
   write of the stretch under one more hold. A task on the host's loop sees
   the engine before a stretch or after it, never half of it; what it can see
   that the pin never shows is the state *before* the current stretch while
   the stretch executes (a history without the message being built, a
   counter not yet moved). Removing this needs the GIL for the whole turn.
   State has one home: the crate's engine state or a slot over it; there is
   no copy in `__dict__` to drift. A message of `engine.history` is one such
   place with two readers: Python changes what the message handed out in
   place, and the history takes the change in before native code reads the
   history again ([`native/engine-surface.md`](native/engine-surface.md), "A
   message changed in place": what is seen, what is not, what it costs). The
   look is accepted at a cost that follows what the host *holds*: a message
   whose handed-out containers nobody but itself holds is not looked at
   again, and every one the host keeps an alias of costs about 0.3-0.8 us a
   look, on the loop's thread on either path of the turn. A host that reads
   every message's metadata and lets it go pays one full look (release
   wheel, `bench/turn_bench.py --only held`, load about 3: loop hold
   0.6-0.9 ms at 3 000 messages, 0.5 ms at 10 000); a host that keeps an
   alias of every one pays it at each read of the turn (hold 1.5-2.5 ms at
   3 000, 6.7-6.9 ms at 10 000, over the 2 ms target). The list attributes
   are live sequences over the state (`engine._steer_queue.append(x)`
   reaches the engine).
2. **Work a turn leaves running, after the turn's end** (owner's decision;
   [`native/bridge.md`](native/bridge.md), "Work a turn leaves running").
   While the turn lives, the branches a fail-fast `gather` leaves and the
   task `shield` keeps are polled with the turn and interleave with it at
   their awaits only. After the end they run on a worker of the runtime,
   beside the next turn of the same engine: each stretch of either is atomic
   under the engine's locks, but two stretches no longer alternate only at
   awaits, as tasks of one loop do. What such work changes is what the branch
   of a batch changes (the dispatch's records of its own call, its hooks, the
   host's tools); keeping it on the loop's thread would need a poller of the
   loop for work nobody awaits. A sync method of a port such work calls after
   the consumer took the end runs as a job of the loop's queue - a callback
   of the loop, so `asyncio.current_task()` is `None` there - in the
   branch's context; before the end it already runs in the consumer's task,
   not the branch's, so the task is not the pin's either way. A Rust host's
   drive keeps no work: it is a task of the runtime from the start, and
   outside a runtime it is lost loudly (ERROR, a panic in a debug build).
3. **Order, tasks and threads of the calls into the host.** A native async
   iterator is not an async generator (`inspect.isasyncgen` is false; no
   `asend`/`athrow`). The async generators the wheel publishes for a turn
   (`QueryEngine.run`, `_query_raw`, `_stream_one_assistant_message`,
   `_drive_one_stream`, `resume`, ...) are real ones and answer `athrow` and
   `aclose` at each event as the pin's do (`test_query_b_throw_parity.py`). The branches of a `gather` are one host task per call,
   so `current_task()` differs between two calls of one branch. A turn its
   consumer polls makes a branch's calls in the pin's order (`rec0 start0
   rec1 start1 rec2 start2`) up to the first call that really suspends; after
   it, and on a turn on the runtime alone, the host sees the calls of
   different branches in a different order (`rec0 rec1 rec2 start0 start1
   start2`), and branches that make different numbers of calls before their
   long one can run that one narrower than the batch: a tier-2 batch over a
   Python blob store on a history past `PROTOCORE_RT_INLINE_MAX_HISTORY`
   may call the summariser one unit at a time
   ([`native/bridge.md`](native/bridge.md), "Where it stopped"). A store's arguments are read when its coroutine runs, not
   at the call, in the places the area pages name. A sync method of an
   object marked `protocore.native.thread_safe` is called on the thread that
   polls the turn, in a copy of the consumer's context: a worker of the
   runtime, or the loop's own thread when the consumer polls
   ([`native/compat.md`](native/compat.md)). Which of the two is not part of
   the contract; that the object may be called off the loop's thread is.
4. *Fixed since `14acf136`* (a policy past a refused write of the partial): see "Fixed since `14acf136`" below.
5. **Values the native types hold differently**, what is left: a non-finite
   float in the argument text of a model's tool call reaches
   `ToolCall.arguments` as `null` ([`native/contracts-core.md`](native/contracts-core.md)),
   and `_parse_byte_result` reads a payload integer beyond `i64` as no bytes
   ([`native/terminal.md`](native/terminal.md)); the rest is fixed since
   `33f8970a` (below).
6. *Fixed since `33f8970a`* (Python's tables for `\s` and IGNORECASE): see "Fixed since `33f8970a`" below.
7. **What the engine's typed state hands out** (the silent part of
   deviation 7 left): the `file_op_facts` list of a `CompactCheckpoint` the
   host made and kept before assigning the checkpoint is copied without a
   warning (a field of a model, not an attribute of the engine). The
   identity of the frozen list items and the lists the turn assigns afresh
   are fixed since `14acf136` (below).
8. *Fixed since `14acf136`* (the per-tool soft cap's lock): see "Fixed since `14acf136`" below.
9. *Fixed since `33f8970a`* (the registry's order): see "Fixed since `33f8970a`" below.
10. *Fixed since `14acf136`* (what the cap reads off a host's `ToolDispatcher`): see "Fixed since `14acf136`" below.
11. *Fixed since `14acf136`* (`fire_lifecycle` and `lifecycle_registry`): see "Fixed since `14acf136`" below.
12. *Fixed since `14acf136`* (policy consultations driven by the host): see "Fixed since `14acf136`" below.
13. *Fixed since `14acf136`* (the user message a turn admits): see "Fixed since `14acf136`" below.
14. *An accepted deviation since `33f8970a`* (the text of a `TypeError` PyO3
    writes): deviation 11 above.
15. **A provider's stream is let go when the attempt is done with it**
    (accepted deviation 19 before; the closing is the pin's own mechanism,
    Python's finalizer of async generators, and only its moment differs). The native turn holds
    the async iterator the provider's `stream_with_tools` returned only
    while the attempt reads it: read to its `message_stop`, failed, or left
    by a turn that is closed or has an exception thrown in, the attempt
    drops its reference at once. Neither the turn nor the pin calls
    `aclose()` itself; Python's finalization of async generators closes the
    generator (the loop's finalizer hook schedules `aclose()`) once the last
    reference goes. On the pin that reference lives in the frames of
    `_drive_one_stream` and its callers until they are released, so the
    provider's `finally` runs after the turn and, in a short turn, after the
    code of the consumer that follows it; on the wheel it goes at the
    attempt's end, and the `finally` runs on one of the loop's next
    iterations - before or after `turn_end`, `run_finalize` and the
    consumer's next line, as the loop schedules it. Nothing tells the host:
    the events, values and state of the turn are the same, and only the
    moment of the provider's own cleanup differs. A stream the turn cuts
    (`stream_tool_call_cut_enabled`, `reasoning_only_stream_cut_ratio`) is closed
    by the turn itself, as the pin closes it, under `stream_cut_notice()`; what
    the provider holds behind its generator (an HTTP response's chain of async
    generators, one finalizer task of the loop for each link) is let go on the
    loop's iterations after that, and the native turn makes fewer of them than
    the pin, so the pin's scenario that asserts the response body closed right
    after the run (`test_a_cut_made_after_the_server_reported_its_usage_charges_that_usage`)
    is answered by `test_stream_cut_provider.py`, which runs the scenario through the pin's adapter over HTTP and asserts the rest of it
    (`test_stream_provider_close_moment.py`: read to its end first, closed
    once, by the end of the loop). What is measured of that node, and why
    its result is the loop's and not the code's: the turn does close the
    provider's iterator, awaited (`aclose()` under the notice), as the pin
    does; what stays open is the chain of httpx generators inside the pin's
    own adapter (`sse_events`, `_prepend`, `Response.aiter_lines`, `aiter_text`,
    `aiter_bytes`, `aiter_raw`, `BoundAsyncStream.__aiter__`,
    `AsyncIteratorByteStream.__aiter__`, the test's `_Body`), which no code of
    the turn holds and the loop's finalizers close, one link in two loop
    iterations. On a release wheel the cut is made on iteration 5, the chain
    is let go one link at a time and the test's `_Body` is closed on
    iteration 23, while `run()` returns on iteration 17 (30 of 30 runs of a
    probe: not closed at the return). The pin, run through the same
    scenario, returns on iteration 27 with the chain done by iteration 17: it
    passes on the iterations its own turn makes after the cut, not on a
    close. How many the native turn makes depends on when the bridge's
    threads wake the loop (12 to 18 on release, 50 to 58 on debug), so the
    node passes 0 to 4 % of the runs on a release wheel (8 of 180 for the
    whole file, 0 of 20 alone) and 120 of 120 on a debug one. The gate
    keeps it as an exception of `outcome = "either"`
    (`export/gate/native_exceptions.d/stream.toml`, `docs/native/gate.md`): a
    pass is not stale and is listed as kept, a failure must carry the
    exception's `expect` or the node is open; no run is repeated. Waiting for
    the chain to end in the turn would count loop iterations or look at the
    loop's private queue, and is not done. Why not removed: closing the stream at a
    fixed point of the turn would be one more call into the host on every
    attempt (`inline_host_calls` 15 for a text turn instead of 14), and what
    the stream holds (an HTTP response, a connection of the pool, a file) is
    released as soon as the turn no longer needs it. Recipe for a host whose
    provider relies on the pin's moment (work in its `finally` that expects
    the turn to be over): do that work after the turn instead - in an
    observer of `run_finalize`, or scheduled from the `finally` with
    `asyncio.get_running_loop().call_soon(...)` - rather than in the
    generator's `finally`.
16. **A hook of the wheel in `gc.callbacks`** (accepted deviation 18
    before). `import
    protocore` appends one callable to `gc.callbacks` (`_gc_phase`), so
    `len(gc.callbacks)` is one more than on the pin and every collection
    calls it at `start` and `stop`; nothing tells the host. It opens and
    closes a collection for the traversals of native objects, so that each
    answers every pass of a collection alike
    ([`native/bridge.md`](native/bridge.md), "The collector"): the first
    read of a native lock in a collection keeps each object it visited with
    a reference of the hook's own until `stop`, visited in every later pass
    once more for that reference, so a cycle through the lock is still freed
    by the collection. Taken out (`gc.callbacks.clear()`, a test suite that
    resets the list), each pass answers for itself again, and a reference a
    worker of the runtime changes between two passes - a lock it takes, an
    `Arc` it clones - can be visited in the first pass and not in the
    second: the collector then clears an object a native store or port
    still holds and lends out (a host object loses its `__dict__`, its
    finalizer runs and its weak references are cleared while it is in
    use). Nothing refuses then either; `protocore.native.runtime_info()
    ["gc_hook_installed"]` says whether the hook is in place. Recipe for a
    host or a test suite that resets the list: put back the callables it
    found there (`saved = list(gc.callbacks)`, then `gc.callbacks[:] =
    saved`). Why not removed: CPython says when a collection starts and
    stops through this list only, and without the hook the answers cannot
    be held for a whole collection.
17. **The moment an outside cancellation reaches a turn that handles a
    thrown exception.** A host that throws into one of the turn's own
    generators (`_query_raw`, `_stream_one_assistant_message`) and has the
    iterating task cancelled while the turn handles the exception (from an
    observer of the request error or of the run's finalization) gets the
    `CancelledError` where the turn next waits on its native side; the pin
    handles the exception without an `await` there and delivers the
    cancellation at the consumer's next await. So the events after the
    throw and the task's ending exception can differ; the coordinates the
    turn fired and the engine afterwards are the pin's wherever the
    cancellation reaches both at the same point, and neither the thrown
    error nor the cancellation is lost. `QueryEngine.run` is not concerned:
    a throw ends the run before it fires a coordinate
    (`test_query_b_throw_cancel_parity.py`). Why not removed: the
    native turn's work between two of the pin's awaits is a step the
    consumer waits for (silent difference 1); answering the cancellation
    only at the pin's await would need the consumer to hold it back across
    a wait the host's task really makes.

18. *Removed* (a `Literal` field left at a default that is text): a field
    of a `Literal` the caller did not give reads back as its default's own
    object, which two fields stating the same text share and which is not the
    literal's argument when the text is not a name, as the pin's class body
    holds it (`LoopConstants().steer_default_mode is
    LoopConstants.model_fields["steer_default_mode"].default`); a given value
    is the argument (`test_types_literal_identity.py`).

19. *Removed* (a rebuild of a Python subclass of `LoopConstants` after its
    own `FieldInfo` default was changed): `class L(LoopConstants)`, then
    `L.model_fields["max_turns_per_run"].default = 7` and
    `L.model_rebuild(force=True)`, and `L()` fills in 7, as the pin's does.
    The rebuild is made of the subclass's own Pydantic model
    (`runtime_constants/subclass.py::rebuild`); a subclass of `ConstantGroup`
    has fields of its own, so the assignment does not reach the group
    (`test_types_rebuild_existing_subclass.py`).

20. **A message's metadata reached through the collector while the message
    is sealed.** A message a host reads every round is kept with what it
    handed out and sealed while nothing of the host reaches it
    ([`native/engine-surface.md`](native/engine-surface.md), "A message the
    host reads every round"), and a look passes a sealed message by. The
    proof is made when the message is sealed, so a host that gets to the
    metadata dictionary (or a list under it) afterwards only through the
    collector (`gc.get_objects()`, `gc.get_referrers()`, which hand out the
    message too since PyO3 0.30) and changes it in place is not seen by the
    next native read: on the pin the dictionary is the message's own data and
    the change is read. The change reaches the engine once the history hands
    the message out again (`engine.history`, a read of the list, a
    `persist_history` that gives the store the messages), as every in-place
    change after a hand-out does. A reference the host holds to a part of the
    metadata (`alias = m.metadata["nested"]`) is not this: the message is then
    not sealed. Why not removed: sealing is what makes a repeated round cost a
    comparison of shapes instead of a look at every message, a collector
    cannot be told that a host asked it for its objects (`gc.callbacks` fires
    for collections only), and a proof repeated at every look reads each
    sealed message's containers, which is the cost sealing saves. Test:
    `test_engine_surface_hot_metadata.py`.

21. **The latency of a summariser batch is `max(read) + max(call)`, the
    pin's `max(read + call)`.** A batch of the compaction's model tiers
    (tier 2, the fold) is one round of calls on the pin: its units are tasks
    that do not suspend before the call, so every call goes out together.
    Here a unit whose original is read back from the blob store is ready
    turns of the host's loop after one that is not, and a call that went out
    before the others were ready would make one batch several rounds of
    calls, which the host sees (the order and the number of its calls). Every
    unit therefore waits at a meeting until each has built its request, and
    a slow read of one unit delays the start of the calls of the others by its
    own time. That is the price of the batch being the same rounds as the
    pin's; the total over the batch is within one read of the pin's when the
    reads are alike. Why not removed: the alternative is the pin's rounds
    broken by the host's own latency. Test: `ctx_batch_rounds.rs`,
    `test_ctx_seeds_first.py`
    ([`native/context.md`](native/context.md), "Seeds first").

Nothing is open beside them: every `source_shape` node has a substitute test
and no node reaches a stand-in (counted at the top of this page). The benchmark targets and the node counts are
reported by the gate on every run ([`native/gate.md`](native/gate.md)).

### Test support is the pin's Python

`protocore.tests_support` (`__init__`, `adapters`, `runtime`) is the pin's
files, byte for byte. A host builds its stores over the in-memory adapters
and writes their state (`self._store`, `self._counter`, `self._calls`); with
native adapters that state did not exist and such a host failed at its first
load. The engine does not accelerate the test doubles: a turn on them calls
their methods as it calls any host's (the text turn: the engine's 14 inline
calls, plus 6 steps of the pin's provider and 2 emits of its event stream).
The benchmark and the engine's own tests build the native turn on private
native twins of six adapters, `protocore._rs._testing`, which are not part
of the package. Tests: `test_providers_tests_support_parity.py`,
`test_integration_text_turn.py`.

### Fixed since `72246ae4`

Each now behaves as the pin, with a test that fails on `72246ae4`.

- **The order of the keys of a dictionary a message hands out, moved in place**
  (`d[k] = d.pop(k)`, `clear()` and `update(...)`, nested ones too): a snapshot of
  the history, `model_dump`, `model_dump_json`, `model_copy` and the request's
  JSON list the keys in the order the host's dictionary holds them, as the pin's
  do. They kept the old order, because the crate's values take two maps as equal
  in any order. It holds for a message's `metadata` (test:
  `test_engine_surface_metadata_order.py`) and for the dictionaries inside it, a
  tool result's `metadata`, its images' and a reasoning item (test:
  `test_types_map_order.py`); a model's other dictionaries were asked too, and
  were the pin's.
- **A failing look in `QueryEngine.sync`** no longer takes the watch off the
  messages it was looking at: a message whose dictionary cannot be read
  (`message.__dict__` with a key that cannot be written as UTF-8) is reported to the host as
  the first error of the look, stays watched, and the others' changes still
  reach the snapshot. Test: `test_engine_surface_sync_error.py`.
- **`self` of a subclass's `__init__` after `super().__init__()`** is the instance
  the constructor returns (deviation 25 states what is left): `type(self)`,
  `weakref`, `object.__setattr__` (3.13 and later), `vars(self)`, `copy` and
  `pickle` were the stand-in's, which refused or answered otherwise. Test:
  `test_types_custom_init_identity.py`.
- **A subclass with an `__init__` of its own held the constructor's input** (a deep
  copy of it, for the life of each instance), and the tables of the module held
  every class made with an `__init__` or a validator, so a class made in a
  function was never freed. Neither is held now. Test:
  `test_types_custom_init_memory.py`.
- **`model_validate_json` of `bytes` and `bytearray`, and of anything else**: every
  native model took a `str` only (`TypeError: 'bytes' object is not an instance of
  'str'`), and the keyword was `text`. It takes the pin's `json_data`: a `str`, or
  bytes that are UTF-8 without a byte order mark, which are read as the text they are;
  any other object, and bytes that are not such text, is the pin's `ValidationError`
  (`json_type`, or `json_invalid` with the bytes as its input), for a subclass of a
  native model (an `__init__` of its own included) as well, where invalid JSON text was
  a `JSONDecodeError`. A `str` costs one type check more than before.
  `model_validate_strings` words its refusals as the pin does: an input that is not a
  mapping is `string_type`, and the lines are in the order of the fields (a missing
  field before an extra one); it took the order of the JSON reading. Test:
  `test_types_validate_json_input.py` (every model of the package, each kind of input,
  subclasses; the probe's answers are the pin's).
- **The ceiling of tracked objects `import protocore` leaves on 3.15** is the
  measured count and 2% (it was the dearest version's and 15%). Test:
  `test_bridge_gc_footprint.py`.
- **A rebuild of an existing subclass of `LoopConstants`** (silent
  difference 19): `L()` fills in the default `L.model_fields` states after
  `L.model_rebuild(force=True)`, and `L.model_json_schema()` and the dump of
  a subclass with fields of its own state a default a rebuild changed. A
  subclass of `ConstantGroup` has copies of its parent's fields, so an
  assignment to its `model_fields` no longer changes the group's. Rebuilding
  a group subclass with a changed default is still refused (deviation 22).
  Test: `test_types_rebuild_existing_subclass.py`.
- **A subclass with an `__init__` of its own** (deviation 25, narrowed to the
  two refusals and the stand-in it states): the body runs before the
  validation, with positional arguments, changed keywords and the pin's
  order of the validators, `model_post_init` and the `after` validators. Test:
  `test_types_custom_init.py` (every answer of the probe is the pin's).
- **The errors of a subclass's validators and fields**
  ([`native/types.md`](native/types.md)): one `ValidationError`, the lines of
  the validators, the native fields and the subclass's own in the order of
  the fields, with `default_factory_not_called`, and a default factory of the
  subclass's own field that takes the validated data reads the native
  fields' as well (it saw only the subclass's own). Test:
  `test_types_subclass_errors.py` (every answer of the probe is the pin's).
- **An integer past 64 bits in a `dict[str, Any]` field** (`Message.metadata`,
  the metadata of a block or a record): kept, dumped, written as JSON, read
  from JSON text, copied and carried by `snapshot()` and
  `resume_from_snapshot()` as the pin does; it was `None` in `model_dump`,
  `model_dump_json` and the snapshot (the field read it back from the
  caller's object), a float from `model_validate_json`, and refused by a
  resume. The document of the Rust value stands such an integer in as an
  object of one key (its hex, under a key made of a random number of the
  process: a dictionary of any shape is data, which the first form turned
  into a number, a refusal or raw JSON), written out again by every
  conversion out of the crate, every JSON text of the workspace included
  (the body of a request of the native provider, the originals a compaction
  stores, the digest of a tool surface; until `31162e23` these wrote the
  stand-in and its key: a model could read the key in a tool's schema and
  forge an integer in the arguments of a call); a process that never meets
  one pays one atomic read per conversion
  ([`native/types.md`](native/types.md)). An integer of more than 4300
  digits is held and written as the pin does; a pickle carries it to a
  process that never met one. This is not deviation 13: the counters of a
  run are still held to `±(2**53 - 1)` by a resume, and a snapshot's
  `history` is the only field that takes a wider integer (the fields the pin
  keeps one in are counters and `session_grants`, which a resume refuses
  loudly). Tests: `test_types_big_integers.py` (every answer of the probe is the
  pin's), `test_types_big_integer_markers.py`, `test_types_big_integer_text.py`.
- **A `Message` in the `history` of `resume_from_snapshot`** (it was a
  `ValueError`, `unsupported type Message`), **`model_fields_set` of a nested
  model** (a `ToolResultBlock` read out of a message listed `canonical_ref`,
  `canonical_content`, `path`, `is_error`, ... that the caller never wrote) and
  **the text of a dump with an integer past 64 bits beside a value that is not
  data** (a float for the integer, or a refusal): all three are the pin's now
  ([`native/resume.md`](native/resume.md), [`native/types.md`](native/types.md)).
  Tests: `test_resume_message_history.py`, `test_types_nested_fields_set.py`,
  `test_types_beyond_data.py`, each a comparison with the pin that fails on
  `63ed0c02`.
- **`model_validate` of a history** (`bench/components.py`, h=3000, not a
  difference of behaviour): a leaf of the input (`None`, `bool`, `int`,
  `float`, `str`) is read without the stack measure the containers keep, and
  the record of the supplied keys of a plain dictionary is kept as two
  buffers (`pydantic::Skeleton`) and written out the first time
  `model_fields_set` or `exclude_unset` reads it, not as a copy of the
  document's shape for each message. Measured against the pin, alternating,
  on a host at load 4-6: `model_validate` x1.02-1.04 before, x0.89 after
  (`model_dump` x0.74-0.77 on both). Test: `test_types_given_record.py` (the
  record read back is the pin's).
- **The body of a subclass's `__init__` is given the instance at any depth and
  from any thread** (deviation 25): `super().__init__()` looked for the frames to
  give it up to 64 frames above the call and in the calling thread's own stack, so a
  call made from a helper 70 frames down, or from a thread the body starts and waits
  for, left `self` the stand-in in every frame. The frames are found up to the
  stand-in's own `__init__` frame, and a call on another thread is given its frames
  and the waiting thread's. Before 3.13 the locals are written back through `ctypes`,
  which a first construction imported and whose failure was swallowed: it is loaded
  when the class is made, a Python without it refuses the class with an
  `UnbuiltError` naming it, and a frame that cannot be changed is named by a
  `RuntimeWarning`. Tests: `test_types_custom_init_identity.py` (a call 300 frames
  deep, a call on another thread, asked of the pin), `test_types_custom_init_frames.py`.
- **`object.__setattr__` through a reference to `self` kept from before the call**
  (a list, an attribute) wrote into the stand-in's own dictionary and was lost: the
  instance did not have it and `vars()` of the reference was another dictionary. The
  reference's `__dict__` is the instance's, what is written to it reaches the
  instance, and the dictionary is shared with a reference that outlives the body.
  Test: `test_types_custom_init_identity.py` (`test_a_write_through_a_kept_reference_reaches_the_instance`).
- **`model_validate_json` of a subclass with an `__init__` of its own or fields of
  its own** read the text with `json.loads`: a `RecursionError` for a text nested to
  the interpreter's limit, and a document nested past the 200 levels the pin's reader
  accepts was read where the pin refuses it. It is read by
  `pydantic_core.from_json`, and a text it refuses is the pin's `ValidationError`
  (`json_invalid`). Test: `test_types_validate_json_input.py`.
- **A JSON text nested past the reference's reader** (200 levels, `json_invalid`,
  "recursion limit exceeded at line 1 column N") was read where the reader of the
  wheel is not that one. `Message.model_validate_json` of an array nested past 200
  (up to about 990, where Python's reader gave up) answered `model_type` and not
  `json_invalid`; the same of every native model, of `ConstantGroup` and of a
  subclass without fields of its own, as `str`, `bytes` and `bytearray`, and with
  an integer past 64 bits in the text (which goes to Python's reader whole). A text
  serde cannot read (past 128 levels) is asked of `pydantic_core.from_json` first,
  and its refusal is the model's `ValidationError`. Test: `test_types_json_nesting.py`.
- **`model_dump_json` of a field nested 127 levels or more** was a `ValueError`
  (`recursion limit exceeded at line 1 column N`): the dump was read back through
  serde to be written again. It answers up to the 255 levels the pin's writer
  reaches; a mirrored mapping nested deeper is the pin's `PydanticSerializationError`
  with the pin's words (the name of the error that was raised, not always
  `PydanticSerializationError`). A field the pin validates (`Message.metadata`,
  200 levels) was refused at 200 and `ToolResult.ui_payload`, `Event.payload` at 199
  (the document's 200 levels counted from the model, not from the field), a field it
  does not at 198 to 199, with a wording of its own; the document holds 256. Test:
  `test_types_nesting_limits.py` (every use of twelve fields at 22 depths, a
  snapshot's history resumed and written again), `test_types_nesting_stack.py`.
- **The native model's `__init__`** (the one `super().__init__()` reaches) ran two
  Python frames on every construction of a native class once a class with an
  `__init__` of its own was made, and stayed after the last such class was freed. It
  answers in one frame, and is taken off with the last class. Test:
  `test_types_custom_init_native_init.py`.


### Fixed since `9655ffc1`

Each now behaves as the pin, with a test that fails on `9655ffc1`.

- **The text of the `AttributeError` of an instance not initialised yet**
  (a body reading `self.model_fields_set` or a missing name before
  `super().__init__()`, on the stand-in): it named the type by its
  `__qualname__` on every version, where CPython names it by `__name__` up to
  3.12 and by `module.qualname` from 3.13 (`__main__` and `builtins` left
  out), and words an unset slot its own way. The stand-in has the interpreter
  make the text from a class of the same name, qualname and module
  (`model/subclass.py`, `_absent`), so it is the pin's on 3.12, 3.13, 3.14 and
  3.15. Test: `test_types_custom_init.py` asks the pin on the wheel's own
  interpreter (`pin_compare.fixture_of(..., same_interpreter=True)`); it failed
  on `63ed0c02` on 3.12 (name) and on every version for a class of another
  module.
- **A default of a host field in `exclude_defaults`** (deviation 22,
  `ToolContext.run_state`): a dump measures a field the crate does not hold
  against the default the dumped class's own copy of the field states, as an
  object, not against the native class's `FieldInfo` (which a subclass made
  before a change never saw) and not as JSON (a default with none made the
  dump a `ValueError`). A default assigned and not rebuilt is not the
  constructor's. `FieldInfo.default = None` and `.default_factory = None` are
  defaults like any other (they were refused as a deletion). Test:
  `test_types_defaults_nested.py`.
- **A model nested in the dumped one with a rebuilt default**
  (deviation 22): measured against the nested defaults the dumped class's
  schema was made with, not refused. Test: `test_types_defaults_nested.py`.
- **`model_post_init` of a subclass with an `__init__` of its own**
  (deviation 25): `super().__init__(**data)` works (it was `TypeError:
  object.__init__() takes exactly one argument`) and calls it. A subclass of
  `ConstantGroup` with a `model_post_init` is made (it was refused when its
  class statement ran), its constructors call the method and return an object
  of the class called (`ConstantGroup.model_validate`, `model_copy` and
  `copy.copy` of a subclass's object were a `ConstantGroup`). Test:
  `test_types_custom_init.py`.
- **`ValidationInfo.data` of a subclass's validators**: holds the fields that
  validated, in order; a field that was given and refused is not in it, and
  not given its default instead. Test: `test_types_custom_init.py`.
- **A `Literal` default that is text** (silent difference 18): the
  default's own object. Test: `test_types_literal_identity.py`.
- **A history or run cause the models refuse for depth**
  (deviation 13): the `ValidationError` of `Message` / `RunCause`, as the
  pin, where it was the budget's `ValueError` past 256 levels. Test:
  `test_resume_deep_validation.py`.
- **`del engine._steer_queue` and `del engine._follow_up_queue`**: delete the
  attribute (reads, `hasattr`, `dir` and `snapshot()` then behave as the
  pin's engine without it) until it is assigned again; the `del` passed, emptied the
  queue and left the attribute in place. Test: `test_engine_surface_delete_queues.py`.

### Fixed since `4925f362`

Each now behaves as the pin, with a test that fails on `4925f362`.

- **`ListProviderChain` and `ContextWindowResolver` took their private
  state on an object** (`chain._index = 0`, `resolver._resolved = {}`):
  only the first row of a class's table was guarded. One refusal per
  class knows every row, and the gate check `member_parity` tries every
  name. Tests: `test_unbuilt_steps.py`, `test_gate_member_parity.py`.
- **A subclass's `model_post_init` was never called.** It is now, on what
  each constructor, `model_validate`, `model_validate_json`,
  `model_validate_strings` and `model_construct` builds, with the call's
  `context` (and not on a copy or an instance handed back as it is);
  `model_validate` and `model_validate_json` of a native model take
  `context`, as Pydantic's do. Test: `test_types_model_post_init.py`.
- **A subclass made after a `model_rebuild` kept the catalog's default**,
  and one made before took the rebuilt one: each subclass holds a copy of
  its parent's fields as they stood when it was made. `QueryEngineConfig()`
  builds its `rc` with the rebuilt default. A dump with
  `exclude_defaults=True` after a rebuild measures against the rebuilt
  default instead of refusing. Tests: `test_types_model_rebuild_subclass.py`,
  `test_types_pydantic_api.py`.
- **`_interrupt_expiry_ms` overflowed past 64 bits.** Test:
  `test_engine_surface_members.py`.

### Fixed since `44b8bd16`

Each was a difference a host met; each now behaves as the pin, with a test
that fails on `44b8bd16` and passes on the pin's.

- **A `Literal` field read back as a new string** (`HookResult.action`):
  `result.action is HookActionKind.DENY` was False. Every field typed
  `Literal[...]` (or a name bound to one, `HookActionLiteral`) reads back,
  dumps and copies as the literal's own argument, and the text constants
  of the package's classes (`HookActionKind.*`, the `name` of every turn
  policy, `DsmlGrammar.name`) are interned, as a class body's are. Test:
  `test_types_literal_identity.py`.
- **Pydantic's class-level names missing on the native models**: 17 names
  on 109 models, and `model_construct`, `model_extra`, `model_fields_set`
  on `ConstantGroup`. `LoopConstants.model_fields[f].default = x` then
  `LoopConstants.model_rebuild(force=True)` gives every new instance the
  default `x`, and setting it back and rebuilding gives the old one. The
  gate check `member_parity` has no rule for these names any more. Tests:
  `test_types_pydantic_api.py`, `test_gate_member_parity.py`.
- **A list assigned to `engine._steer_queue` / `_follow_up_queue` copied,
  with a `CopiedContainerWarning` every round**: the list is the queue
  (`test_engine_surface_queue_alias.py`).

### Fixed since `33f8970a`

Each was a silent difference; each now behaves as the pin, or says so where
it cannot, with a test that fails on `33f8970a` and passes on the pin's
reference interpreter.

- **Values the native types hold** (silent 5). The engine's set attributes
  (`_pending_reads_satisfied`, `_longfile_truncated_paths`,
  `_circuit_broken_tools`, ...) are live sets that `isinstance(x, set)`
  takes for sets, with every operation and method of a `set` (a copy is a
  plain `set`; `type(x)` is the extension's class, accepted deviation 12) -
  `test_terminal_live_sets.py`; `snapshot()["compaction"]["summarised_turn_ids"]`
  is the interpreter's order of the pin's set (the engine keeps the order the
  anchors were summarised in and lists a `set` made of them) -
  `test_resume_summarised_turn_ids_order.py`; `classified_reason` keeps the
  verdict's own value when it is JSON data, and an object that is not is
  carried as its text with a WARNING `DIAG query.classified_reason_not_data`
  naming its type - `test_stream_classified_reason.py`,
  `test_bridge_classified_reason_object.py`; a hook's `$regex` the `regex`
  crate cannot read is taken as one that could match with a WARNING
  `DIAG query.hook_matcher.regex_unread` naming the pattern (since
  `52854a72`: look-arounds and backreferences are read, and the WARNING is
  once per pattern; see below) - `test_dispatch_hook_regex_unread.py`. The advertised and
  loaded tool names reach a tool's metadata as the pin's `frozenset`s.
- **Python's tables** (silent 6). Every pattern of the reference is read
  through `runtime::text_analysis::pyre` - the narration, carrier,
  compaction, ledger and session-heading patterns, the stated-window and
  provider-refusal phrasings, the dispatcher's module patterns, the
  command-name tag and a hook's `$regex`. At `33f8970a` this covered `\s`
  and the folding of `i` only; `\w`, `\b` and scoped flags were the
  crate's until `52854a72` (see below). Tests: `text_analysis.rs`
  (`translated_patterns_match_what_python_matches`),
  `test_tools_python_regex_tables.py`, `tools_pyre_corpus.rs`.
- **The registry's order** (silent 9). The registry keeps its tools in the
  order they were registered (a tool registered again keeps its place, an
  unregistered one leaves the others in theirs), so `_snapshot()` and a
  replaced `AnalyzedCatalogue` see them as the pin's dict does. Test:
  `test_tools_registry_order.py`.

### Fixed since `14acf136`

Each was a silent difference (or, for the first, the loud deviation 1); each
now behaves as the pin, with a test that fails on `14acf136` and passes on
the pin's reference interpreter.

- **A refused write of the partial** (deviation 1, silent 4;
  [`native/stream.md`](native/stream.md)). The loop's own write of a failed
  attempt's partial, when refused, is the `record_partial_attempt`
  callback's error: the `TurnError` travels inside the `PortError` and
  leaves the policy at the call, as the pin's exception does. A policy that
  raises it on ends the turn with the loop's own error; one that catches it
  goes on. Test: `stream_partial_attempt.rs`
  (`a_refused_write_of_the_partial_is_raised_at_the_call`).
- **What the engine's typed state hands out** (silent 7;
  [`native/engine-surface.md`](native/engine-surface.md), "Live lists").
  `RuleFile`, `CommandGrant` and the paths read as one object between reads
  (the object put in, else the one first read); `usage_rows` and the
  live-control queues, which the pin's turn assigns afresh, leave a host
  that kept the old sequence with the old list. Test:
  `test_engine_surface_turn_replaced_lists.py`.
- **The soft cap's lock** (silent 8; [`native/dispatch.md`](native/dispatch.md)).
  `cap_state.lock` ends as on the pin: the lock it had, the run's shared
  lock, or a fresh `asyncio.Lock` when neither can be awaited. Test:
  `test_dispatch_soft_cap_lock.py`.
- **A host's `ToolDispatcher`** (silent 10; [`native/dispatch.md`](native/dispatch.md)).
  `_roles`, `_resilience_classifier` and an override of the cap are seen at
  each application of the cap, as the pin's lookup does. Without a change
  to the object's type or instance `__dict__` since the last read the check
  is one atomic load (the interpreter's type and dictionary watchers move a
  counter); no call into Python on a round. Test:
  `test_dispatch_host_dispatcher.py`.
- **`fire_lifecycle` and `lifecycle_registry`** (silent 11;
  [`native/policies.md`](native/policies.md)). `lifecycle_registry` is
  built; `fire_lifecycle` asks it by its module name, so a replacement is
  called; a turn opened while it is replaced is refused (deviation 2).
  Tests: `test_policies_fire_lifecycle_engine.py`,
  `test_policies_lifecycle_registry_wheel.py`.
- **Policy consultations driven by the host** (silent 12;
  [`native/terminal.md`](native/terminal.md)). The flags and the outcome
  reach the host's `TurnContext` before each event the consultation yields,
  with a new outcome object where the pin assigns one. Test:
  `test_terminal_consultation_writes.py`.
- **The user message a turn admits** (silent 13;
  [`native/engine-surface.md`](native/engine-surface.md), "`engine.history`").
  `engine.run(msg)` puts `msg` itself into the history and the provider's
  request. Test: `test_engine_surface_user_message.py`.

### Fixed since `52854a72`

Each was a silent difference; each now behaves as the pin, or refuses
loudly, with a test that fails on `52854a72`.

- **A host's `ToolDispatcher` on 3.13 and 3.14** (silent 10;
  [`native/dispatch.md`](native/dispatch.md)). From 3.13 a class gets at
  most 1000 version tags and, past them, its changes call no type watcher,
  so after about 1000 changes of the dispatcher's class the cap kept
  answering from the `_roles` and classifier it had read. A read is now
  kept only while the type holds a tag after it; otherwise the object is
  read at every application, as the pin reads it. Unchanged: one atomic
  load per application while nothing changed. Test:
  `test_dispatch_host_dispatcher.py` (1500 changes of the class, each seen
  by the next turn; run on 3.12, 3.13 and 3.14).
- **Validation options of a native model's subclass**
  ([`native/types.md`](native/types.md)). `strict`, `extra`,
  `from_attributes`, `by_alias` and `by_name` were taken and dropped; they
  are refused with a `TypeError`, as the native parent refuses them, unless
  the value asks for nothing. Test: `test_types_subclass_options.py`.
- **`re`'s grammar and tables in `pyre`** (silent 6). `\w`, `\W`, `\b` and
  `\B` are `re`'s (`str.isalnum()` or `_`: `²` is a word character, the
  combining mark of a decomposed `ё` is not), `\d` and `\s` are the
  running interpreter's tables (Unicode 15.0 on CPython 3.12, 15.1 on
  3.13, 16.0 on 3.14, 17.0 on 3.15; `text_analysis/tables.rs` carries all four),
  IGNORECASE folds as that interpreter's `re` folds (`İ`, `ı` with `i`, `I`;
  the Kelvin sign and the long s; nothing a later Unicode added) and only inside a
  scoped `(?i:...)` / outside `(?-i:...)`, `$` matches before a final
  newline, `\Z`, `(?a)`, `(?x)`, `{` without a repetition, `[` in a class,
  octal and `\u` escapes, look-arounds and backreferences are read, and
  `re.finditer` and `re.sub` take an empty match right after a match. The
  patterns run with `fancy-regex`, which hands every part without a
  look-around or a backreference to the `regex` crate. A construct `re`
  reads and `pyre` does not (`\N{...}`) is an error, never another reading.
  Test: `tools_pyre_corpus.rs` - every pattern a module of the pin compiles
  (80) and 51 more, each over 44 texts (ASCII, Cyrillic NFC and NFD, `²`,
  `İ`, `ı`, emoji with a joiner, U+001C..U+001F, other digits): 5 764 sets
  of matches and groups, as `re` finds them on the reference interpreter
  (`export/scripts/gen_pyre_corpus.py`); `52854a72` differs on 453. Left
  as it is: after an empty match, a match that `re` would find at the same
  place by a later alternative is looked for one character on. A search the
  engine gives up on is deviation 17, never no match; a `{` is read as
  `re`'s parser reads it (digits and one comma), so the translation is
  linear in the pattern (a pattern of 200 000 unclosed braces translated in
  54.6 s at `27237913`).
- **`engine.compaction_state`'s collections**
  ([`native/context.md`](native/context.md)). `isinstance(x, set/list/dict)`
  was false for `summarised_turn_ids`, `blob_refs_created`,
  `failed_anchor_keys`, and the set operators, `copy()`, `sort`, `+`, `|` of a
  dict, `popitem`'s order, a copy and a pickle differed or failed. They now
  answer as the pin's builtins; what remains is deviation 15. Test:
  `test_ctx_compaction_state_views.py` (every answer the pin's but those two).
- **A hook's `$regex`** (silent 5, m3). Read through `pyre` (look-arounds,
  backreferences), compiled once per pattern; a pattern `re` refuses is no
  match, as on the pin; one still unread warns once per pattern, not on
  every call. Test: `test_dispatch_hook_regex_unread.py`.

### Fixed since `27237913`

Each now behaves as the pin, with a test that fails on `27237913` (or on it
with the test hook of the commit that adds one).

- **An exception thrown into a turn at its usage, `response_received` or
  `request_error` event** (SOL-R3's rest). The usage commit and
  `response_received` sit inside the attempt's `try` in the pin and
  `request_error`'s event inside the outer one: thrown in there, the
  exception fails the attempt (`request_error` fired with it, then the
  ranked recovery); thrown in at `request_error`'s own event, it is the
  failure in place of the first. The wheel raised it out of the generator.
  Test: `test_query_b_throw_parity.py` - every event of nine generators over
  five turns, each with `athrow(ValueError)`, `athrow(GeneratorExit)` and
  `aclose()` (every answer the pin's).
- **A stream left mid-turn in a cycle through its task.** The drive kept
  its consumer's task strongly while the turn waited for the consumer, so
  `Task -> TurnStream -> Task` was never collected; it keeps a weak
  reference and the task's context now, and the collected stream closes
  the turn. Test: `test_rt_stream_cycles.py` (the pin's answer, and a
  thousand turns left mid-way leaving no task and no growth of `RssAnon`).
- **The collector's answers across its passes** (M2). An answer about an
  `Arc` is kept with a weak count of its allocation, so an object a
  finalizer makes at a freed one's address is answered for itself; a lock
  is read once per collection without waiting and what that read saw is
  visited in every pass, so a lock held past any wait no longer drops a
  child from a later pass. Tests: `test_rt_gc_traverse_stable.py`.
- **A cycle through a native lock or an engine's ports freed, not only
  finalized.** The reference the collection keeps of what it read under a
  lock was visited once where CPython's count after the finalizers
  (`handle_resurrected_objects`) has it twice - the lock's and the
  collection's - so every such cycle was put back alive into the old
  generation by each collection, its weak references cleared; a weak
  reference could not tell. Each later pass visits the kept reference too
  now. Test: `test_rt_gc_cycles_freed.py` (live instances counted with
  `gc.get_objects()`: 100 of 100 cycles left on `640ef3fe` for an engine
  and its provider, tool or dispatcher, a registry and its tool, a bus and
  its handler; none now, with the hook and without it).
- **A context var that refers back to the consumer's task.** The drive kept
  the task's context strongly where the collector could not see it, so a
  value of a context var that refers to the task (a request scope) kept
  the `Task -> TurnStream` cycle alive. The stream visits the contexts its
  drive keeps now. Test: `test_rt_stream_cycles.py`.
- **A count past the range written into an engine counter** was held and
  refused later by `run()`/`snapshot()` with `UnbuiltError`; it is the
  `ValueError` of deviation 16 at the write now, nothing changed. Test:
  `test_engine_surface_counter_range.py`.
- **A logger's `_cache` assigned another dictionary** while the old one
  lived: the copy answered from the old one. Test:
  `test_bridge_log_levels_assigned.py` (`cache_replaced*`).
- **A host loop whose `loop.time()` is not a time** (infinite, NaN,
  negative) panicked the native timer; it is read as `asyncio` reads such a
  deadline and said as an ERROR. Test: `test_rt_loop_time_range.py`.
- **A host client's `br`, `zstd` or chained encodings** were inflated a
  socket piece at a time without a limit, and the helper imported a private
  module of `httpx`. Deviation 14 now holds for every encoding. Test:
  `test_native_provider_encodings.py` (`gzip, gzip` inflating to 1 GiB: 2 GiB
  peak growth before, under 96 MiB now).
- **A keep-reads search given up on one record** failed the masking tier on
  every compaction pass while the record stayed; the record is kept and the
  tier goes on (deviation 17). Test: `test_ctx_keep_reads_give_up.py`.
- **A run's usage total** could pass the `2**53 - 1` a resume takes back;
  it is held to that range (deviation 16). Test:
  `test_policies_usage_total_range.py`.
- **A snapshot's `set` subclass or `Mapping` that yields past its length**
  was iterated without end past the budget counted for it; it is read up to
  its length. Test: `test_resume_snapshot_stated_length.py`.
- **A tool message admitted into a run** was appended under one hold of the
  state and its turn counted under another; both are one hold now. Test:
  `integration_admit_one_hold.rs`.
- **A level assigned without `setLevel`** (`logger.level = ...`,
  `root.level = ...`, `logger.disabled = ...`). The bridge filtered records
  by the level it read at the last emptying of a cache and, delivering, made
  its logger with `get_logger` again, which set a `NOTSET` logger back to
  WARNING. It filters by a copy of each logger's `isEnabledFor` cache now,
  and keeps the logger it made. Test: `test_bridge_log_levels_assigned.py`.
- **A host `ToolDispatcher` given another class or dictionary**
  (`d.__class__ = ...`, `d.__dict__ = ...` with the old one alive). The cap
  compares the object's type and dictionary pointers with the ones it read
  them with at each application. Tests: `test_dispatch_host_dispatcher.py`.
- **The Deep strategy's steps on a host engine** take no GIL of their own:
  they work on the caller's. Test: `test_policies_gil_entries.py`.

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
