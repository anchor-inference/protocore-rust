# Python drop-in substitution

A host that today does `from protocore.runtime.query_engine import QueryEngine`
must be able to install this project’s wheel instead of
the upstream core (`anchor-inference/protocore`) and keep that line. This file is the ABI the wheel
owes Python. The translation mechanics live in [`export.md`](export.md).

“Seamless” is not a marketing word here. It is a finite list of
observable commitments, checked by running the upstream test suite
against the wheel.

The turn behind those imports is meant to be GIL-free when collaborators
are the native classes this wheel exports; today it is not — it runs in
`crates/protocore-py` under the GIL (see "Current state" in §7 and in
[`native.md`](native.md)). Passing a plain Python Protocol object is
allowed and is a **compatibility lane**.

---

## 1. Install and import

| | upstream | this project |
|---|---|---|
| Distribution name | `protocore` | `protocore-rust` |
| Import name | `protocore` | `protocore` |
| Version | `2.0.0a3` (pyproject) | same, plus a local identifier `+native.<sha>` while the pin moves |
| Wheel tag | `py3-none-any` | `cp312` (abi3-py312) |

Only one of the two distributions may be installed in an environment.
They both own the top-level package `protocore`. Last writer would win
and the result would be undefined; the compat harness never installs
both.

The extension module is `protocore._native` (maturin `cdylib`). Public
imports do not mention `_native`. The facade under `python/protocore/`
re-exports the upstream graph:

```text
from protocore import Message, RuntimeConstants, tool
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.query import query
from protocore.tests_support.adapters import InMemoryLLMProvider
```

---

## 2. Load-bearing surface

A host is substituted when all of the following keep working without
edits. Anything not on this list may change later; anything on this list
is a regression if it breaks.

### 2.1 Construction

`QueryEngine` still takes keyword-only:

```text
QueryEngine(
    config=QueryEngineConfig(...),
    llm_provider=...,
    tool_registry=...,
    event_stream=...,
    hook_manager=...,
    skill_store=...,
    blob_store=...,
    compaction_provider=None,
    provider_chain=None,
)
```

Default collaborators are the **native classes** this wheel exports
(`InMemoryLLMProvider`, `InMemoryToolRegistry`, …). They satisfy the
upstream method names (`queue_response`, `stream_with_tools`, …) so
existing construction code keeps working, and the turn does not take
the GIL.

A host may still pass a plain Python object that duck-types the
upstream Protocol. Missing methods fail at the call, as today. That
object is wrapped only in `protocore-py`; each method takes the GIL.
That is the compatibility lane, not the README default.

### 2.2 Mutable engine state the host touches

The README and the tests both do this:

```text
engine.history.append(Message(role=MessageRole.user, content_blocks=[...]))
async for event in query(engine):
    ...
print(engine.state)
```

Required to remain true:

- `engine.history` is a mutable sequence of `Message`. `append` / index /
  iterate persist. A snapshot taken after `append` contains the new
  message. Internally this is a native vector plus a Python proxy —
  **not** a CPython `list` the loop walks under the GIL. See
  [`native.md`](native.md).
- `engine.state` is the `LoopState` enum, compared with `is` / `==` as
  in the tests (`engine.state is LoopState.COMPLETED`).
- `engine.config`, `engine.llm`, `engine.tools`, `engine.events`,
  `engine.hooks`, `engine.skills`, `engine.blobs` remain readable.
- `engine.stop()`, `engine.rearm()`, `engine.snapshot()`,
  `await engine.resume_from_snapshot(snap)`, `engine.run(message)` keep
  their signatures.
- Host-attached attributes used in production (`engine._helpers`)
  survive a turn. Rearm classification (what is preserved vs reset)
  matches upstream; the inventory is generated from the constructor,
  not maintained as a second handwritten list.

### 2.3 `query(engine)` calling convention

`query` is a **sync** function. On the call, not on the first
`__anext__`, it runs `_reset_per_turn_state` and returns an async
iterator of `TurnEvent`. Making it an `async def` / async generator is a
substitution break: a host that constructs the iterator and later
iterates it would observe the previous turn’s latches.

`QueryEngine.run` remains the async helper that appends, snapshots, and
iterates the private generator.

`engine.drive()` does not exist today; `query()` / `run()` are the only
ways to drive a turn, and the turn holds the GIL throughout
([`native.md`](native.md)). In the target design,
`await engine.drive()` is the **production** Python entry for a GIL-free
turn: same admission as `run()`, events go to the native
`IEventStream` (projected public events and snapshots), nothing is
yielded to Python. `query()` / `run()` stay the drop-in iterators and
do not also emit live events onto the stream (the host forwards, as in
upstream), so a test that iterates does not double-publish. A host
that keeps `async for event in query(engine)` still works and still
pays the GIL per event.

### 2.4 Types hosts construct

`Message`, `TextBlock`, `ThinkingBlock`, `ToolCall`, `ToolResult`,
`ToolDefinition`, `RuntimeConstants`, `TurnEvent`, `LLMRequest`, and the
rest of the upstream type system must be constructible with the same
keyword arguments. Frozen / `extra="forbid"` behaviour is preserved.

Hosts and tests call Pydantic methods. Every native model implements all
seven of them:

- `model_dump(mode="json" | "python")`
- `model_dump_json()`
- `model_validate(...)` / `model_validate_json(...)`
- `model_copy(update=...)`
- `model_fields`
- `model_json_schema()`

Reading the *model* rather than an instance works the same way. `model_fields`
is a mapping of declared name to a field object with `annotation` (the type
itself, read in the namespace of the module that wrote the annotation),
`rebuild_annotation()` (that type with the field's bounds put back on it),
`description`, `default` and `is_required()`. `model_json_schema()` is the same
document pydantic produces for the same declaration — titles, `$defs`, bounds
and all. Both are generated from the modules that declare the models, so a
field a model does not declare is absent from both.

A native type declared on a pydantic model or on an HTTP endpoint is both
checked and described: the 26 conversation types in
`protocore.contracts.types` carry `__get_pydantic_core_schema__` and
`__get_pydantic_json_schema__`, so `FastAPI.openapi()` renders a response model
that names one of them.

`export/analysis/model_api_matrix.py` is what holds this: run under both
interpreters it prints every model's schema and every field's annotation,
requiredness, description, default and rebuilt annotation, and the two outputs
are diffed.

`isinstance(obj, Message)` works. `isinstance(obj, pydantic.BaseModel)`
is **not** promised: native types are not Pydantic models. Hosts that
rely on BaseModel specifically (rare; 104 test hits are on our own
types) must use the type itself.

### 2.5 Protocols and typing

`ILLMProvider` and the other `I*` names still import from
`protocore.contracts`. For typing they remain `typing.Protocol` (Python
stubs / shim modules). At runtime they need not be the objects the host
subclasses — upstream hosts already duck-type.

`@tool` remains a Python decorator. It keeps using `inspect` and
Pydantic `TypeAdapter` on the host’s coroutine. The `Tool` ABC it
produces is acceptable to the native registry.

### 2.6 Snapshot JSON

`snapshot()` returns a `dict` whose keys and value shapes match
upstream at the pinned revision (`history` is a list of
`Message.model_dump(mode="json")`, `state` is the loop-state value,
latches, usage, compaction, verification, deadline clock, …).

A snapshot produced by upstream `c326b1a` must resume on the native
engine, and the reverse. This is the cross-process story the core
already advertises; substituting the implementation must not introduce a
second snapshot dialect.

### 2.7 Events

`async for event in query(engine)` yields `TurnEvent` with the same
`type` / `run_id` / `payload` taxonomy. Payload keys used by hosts
(`stop_reason`, `turn_id`, token fields) stay.

---

## 3. What the native loop calls back into Python

This section is the target design. Today the turn runs in
`crates/protocore-py` over Python objects with the GIL held, the provider
stream is always a Python async iterator, and waiting is asyncio through the
binding's own coroutine bridge ([`native.md`](native.md), "Current state").

**On the native lane: nothing inside the turn.** In-memory adapters are
Rust. LLM streaming, compaction, permission, snapshot, native tools —
no GIL.

**At the Python-host boundary:** converting a `TurnEvent` for
`async for` takes the GIL for that yield and releases it. Constructing
the engine from Python takes the GIL at the call, not for the rest of
the turn.

**On the compatibility lane only:** each Protocol method on a plain
Python collaborator takes the GIL. The hot path is
`ILLMProvider.stream_with_tools` — one Python `__anext__` per provider
delta — and that **voids the GIL-free guarantee** for those calls.

Rules for that lane, so it does not deadlock:

- Use `pyo3-async-runtimes` with the tokio runtime the native loop
  already sits on. Do not start a second asyncio loop.
- Hold the GIL only for the Python call and the conversion of that one
  event into a native `ProviderDelta`. Release it while waiting on
  tokio work.
- Convert errors by **type name and constructor kwargs** so
  `except LLMRateLimitError` still distinguishes rate-limit from
  timeout from context-window.
- `count_tokens` is sync in upstream. Call it as sync, under the GIL.
- Do not batch provider events unless a stream-segmentation test proves
  identity.

Do not put this wrapper in `crates/protocore`.

---

## 4. Async and the GIL: failure modes we will test for

These are substitution bugs even if unit tests on a single-threaded mock
pass:

1. **Reset-after-await.** If `query` is accidentally `async def`, a host
   that looks at `engine.state` between the call and the first iteration
   sees the previous turn.
2. **History lost across the boundary.** `append` on a proxy list that
   does not write through.
3. **GIL taken on the native lane.** `query()` with `InMemoryLLMProvider`
   must not enter CPython except to yield events the Python test asks
   for. A PyO3 callback on `stream_with_tools` in that lane is a
   feature regression.
4. **Provider stream deadlock (compatibility lane).** Native code holds
   the GIL while polling a Python async iterator that needs the event
   loop; or the Python iterator tries to call back into a `#[pyclass]`
   already borrowed.
5. **Dropped deltas (compatibility lane).** Batching provider events to
   save GIL trips changes SSE timing. Do not batch unless a test proves
   identity.
6. **Snapshot key drift.** A serde rename the reference's JSON does not
   use. `export/analysis/snapshot_abi.py` is what catches it: the same
   file is run under both interpreters and the two dumps are diffed, in
   both directions, and once more after driving the next turn.
7. **False “no GIL” claim.** Advertising a GIL-free *Python process*
   because the crate is Rust. The yield-point GIL is real; document it.

---

## 5. mypy and `py.typed`

Upstream is `py.typed` and mypy-strict for the package. The facade
ships `py.typed`, and beside every extension module a stub written from
the declaration the reference makes for the same name: the same bases,
the same fields, the same signatures, the same defaults.

```bash
python3 export/scripts/gen_native_stubs.py --write   # 92 stubs
python3 export/scripts/gen_native_stubs.py --check   # stale or unreadable -> non-zero
```

Nothing in a stub is invented. Each name the facade takes out of
`protocore._native` is declared upstream in ordinary Python, and the stub
carries that declaration; the handful of names that are the extension's
own — the text a facade compiles into a pattern, a table it reads — have
their shape read off the object. Because the models keep `BaseModel` as
their base, a checker synthesises the same constructor the reference
gives it, field for field.

What that buys: the same file run under both interpreters with
`mypy --strict` reports the same thing, character for character. Without
the stubs it did not — a `model_dump` came back as `Any` and three
returns in a fifty-line consumer were errors the reference never raised.

A facade module also names every upstream declaration in its `__all__`.
The reference declares those names in the module a consumer imports them
from, so an import of one works there whether or not `__all__` mentions
it; here the same name is imported from the extension and bound again,
which a checker reads as a private binding unless the module says
otherwise. See §6 for what that changes.

Names a class writes with a leading underscore are not in the stubs,
because the extension types do not carry them — also §6.

Implementation types behind `_native` are not part of that surface.

---

## 6. Where this differs from the reference

Everything below is a place the two implementations do not agree. Each is
here because it was found and measured, not because it was expected; the
list is what a host should read before assuming a behaviour carries over.
None is reachable from the documented surface used the documented way, but
several are reachable from a test.

- `ToolContext.model_copy` drops an update key that is not a declared field and
  ignores `deep=`. A pydantic model puts an unknown key straight into its
  instance dictionary; a frozen extension type has nowhere to keep one.
- `ToolPermissionGate.check` reads its arguments when it is called rather than
  when it is awaited. Observable only to a caller that builds the awaitable and
  never awaits it. `seal_candidate_and_persist` is the same shape.
- `QueryEngine.run` validates the continuation before it reaches for the loop,
  where the reference imports the loop first. Unobservable.
- `InMemoryEventStream.subscribe` replays the backlog and ends, where the
  reference then waits for the next write.
- A hook matcher's `$regex` is matched by Python's own `re` in the wheel:
  `re.compile(f"^(?:{pattern})$").match(name)` called from the binding, a
  pattern that raises `re.error` matching nothing, and anything else `re`
  raises (`RecursionError` on deep nesting, `OverflowError` on a repeat count
  past its limit, `ValueError` on a count with too many digits) raised out of
  the predicate, as on the reference. Where the wheel's answer still differs:

  - `re` runs with a different number of Python frames on the stack than in
    the reference's turn, so the nesting depth at which `RecursionError`
    starts may differ by those frames;
  - the matchers are converted to JSON values before they are read, and
    three inputs the reference answers are refused there with an exception
    out of the predicate: a matcher key that is not a `str` (`TypeError`;
    the reference answers "could match", as for any field other than
    `tool_name`), a `$regex` given as
    `bytes` (`ValueError`; the reference answers "no match"), and a `$regex`
    holding an unpaired surrogate (`ValueError`; the reference compiles and
    matches it — see the surrogate entry below);
  - the same conversion turns a `tuple`, `set` or `frozenset` into a list and
    a float NaN into `null`, so `$nin` and `$exists` read a different value
    than the reference does. `{"$nin": ("Read",)}` and the same with a set
    answer "no match" for `Read` where the reference, which takes only a
    `list` there, answers "could match"; `{"$exists": float("nan")}` answers
    "no match" where the reference's `bool(nan)` is true. `{"$in": ("Read",)}`
    errs the other way ("could match" where the reference answers "no
    match"). Matchers loaded from JSON cannot carry these values; a host that
    builds a `HookSpec` in Python can.

  A Rust host that uses `crates/protocore` without Python has no `re`.
  There `hook_matchers_could_match_tool` answers with `fancy_regex`, which is
  not the reference's answer: it says "could match" for any pattern it does
  not compile, any pattern over 4096 bytes, a match it abandons at its limits,
  and any pattern that uses a construct the two engines may read
  differently: any escape other than the few both read alike (escaped ASCII
  punctuation and space except `\<` and `\>`, which `fancy_regex` reads as
  word boundaries; `\a` `\f` `\n` `\r` `\t` `\v`; `\x00`–`\x7f`, `\uHHHH`,
  `\UHHHHHHHH`; backreferences are not on the list, because a group repeated
  by `+` holds an empty last pass in `re` and the previous one in the
  engine), named backreferences `(?P=`, `$` inside
  the pattern, inline flags, conditional groups, nested classes and doubled
  `&`, `~` or `-` in a class. The escapes are an allowlist, so an escape a
  later engine release gives a meaning stays on the "could match" side.
  Measured against `re` on about 480,000 pattern–name pairs, it never
  answered "no match" where `re` matches; it answers "could match" for many
  patterns `re` refuses or would not match, which costs a call its place in a parallel batch, not an approval. A host
  with Python passes its own matcher through
  `hook_matchers_could_match_tool_with`.
- A `str` holding an unpaired surrogate is refused at construction, where the
  reference stores it and hands it back unchanged:
  `Message(role=..., metadata={"text": "bad\ud800"})` raises
  `ValueError: UnicodeEncodeError`. Python allows such a string and Rust's does
  not exist — every text a model holds is kept as UTF-8, and an unpaired
  surrogate is not UTF-8. Reachable from a host that puts text a tool produced
  into a model's metadata without checking it; the refusal is at the boundary
  rather than later, which is the only place it can be.
- A field a model holds hands back an equal value, not the same object:
  `record.origin is record.origin` is false here and true on the reference. It
  is not only a field holding a model — a tuple, a frozen set and a mapping are
  rebuilt on every read too, so nothing but a scalar answers `is` the way the
  reference does. The value compares equal, dumps identically and reads the
  same; only the identity differs. Reachable from a caller that compares with
  `is`, keys a dictionary by identity, or takes a weak reference.

  `QueryEngineConfig` is the exception, because the reference declares it as a
  frozen dataclass rather than a model: it keeps what it was handed instead of
  validating it into a value of its own, so `rc` and `tool_visibility_policy`
  hold the objects a caller passed and hand the same one back every time. It
  goes only that far — a mapping handed for `rc` is still read into a snapshot
  here, and refused where it does not state one, where the dataclass keeps the
  mapping and fails later at the first read of a field.

  The models cannot follow, because their fields go through validation, which is
  entitled to answer with something other than the object it was handed — a
  mapping read into a model, a value coerced, a model of another class — and
  telling the cases apart means keeping a second record of the caller's input
  beside the one every construction already keeps.
- A `@model_serializer` or a `@field_validator` declared on a subclass of a
  model does not run. A `@field_serializer` does: a dump reads pydantic's
  decorators off the class the instance was built as, applies them to the fields
  they name, and answers `mode`, `when_used`, a wrapping serialiser's handler
  and the argument one asks about the call with. The other two cannot follow —
  a whole-model serialiser would have to replace a dump written from the native
  value, and a validator would have to run inside a construction that is over
  in Rust before the Python class body exists.
- A copy of a model built as a class written in Python is a value of the class
  the reference declares, not of the class it was built as: `copy.copy`,
  `copy.deepcopy`, `model_copy`, `pickle` and `model_validate` of anything but
  the instance itself all hand back the base. So does a field of another model
  that was handed one. A subclass that respells a field therefore serialises the
  way its base does once it has been copied or put inside another model, and two
  models of the same content compare equal here where pydantic compares the
  classes too and says they are not.
- Two serialisers declared over the same field are accepted, and the one
  declared last answers. pydantic refuses the class outright with
  `PydanticUserError: Multiple field serializer functions were defined`, which
  it can do because it builds the class; a class deriving from an extension type
  is built by `type`, and there is nowhere to stand between the decorator and
  the first dump.
- A module's `__all__` names every name the module declares, where the
  reference's own `__all__` names a subset of them. `from protocore.contracts.types
  import *` therefore binds names the reference's star-import leaves out; importing
  any one of them by name behaves the same on both, which is what a checker and a
  host actually do.
- 67 of the 113 names an upstream class writes with a leading underscore are absent
  here: 38 validators and 4 serializers, whose work is done in the constructor;
  4 attributes and 21 methods whose work is done in Rust. `check_surface.py` reads
  a class's public members and does not read these, so a green run does not speak
  for them. Reachable from a test that reaches into a class, not from the
  documented surface.
- `protocore.__version__` is the reference's own string, character for
  character. The reference's module-level version and its distribution metadata
  do not agree with each other, and a host reading a version off `import
  protocore` reads the module-level one, so that is the one that has to match.
- `importlib.metadata.version("protocore")` raises `PackageNotFoundError`. That
  question is asked of the installer, not of the package: it means "which
  version of the distribution named `protocore` is installed", and the answer
  here is that none is — this is `protocore-rust`. Claiming the name would make
  the installer report a distribution that is not there, which is worse than
  saying so. A host that wants the version behind `import protocore` reads
  `protocore.__version__`; a host that wants the distribution that supplied it
  reads `importlib.metadata.packages_distributions()["protocore"]`, which is the
  mechanism for exactly this question, and then asks that name for its version.
  (An editable install answers nothing there, as it does for any package: the
  mapping is read out of the installed file list, which an editable install
  does not have.)
- `QueryEngineConfig()` and `ToolDispatcher()` and `QueryEngine()` with no
  arguments build a degenerate object where the reference raises a `TypeError`
  from its initialiser. The reference's construction takes no arguments and its
  initialiser asks; an extension type has only the one entry point, and a
  subclass that writes its own initialiser must be constructible — which is
  what a recording double is. The dispatcher refuses when it is asked to
  dispatch; the engine reaches for a provider that is not there.
- A model built from a mapping reports the FIRST problem it finds, where
  pydantic reports every problem at once. A caller matching on a message that
  names one of several errors may not find it.
- `model_copy` on the native models validates the update, where pydantic writes
  it into the instance without checking. A native model has typed storage and
  nowhere to keep a value that is not of the field's type. A value of the right
  shape — a model instance included — reads back the same; one of the wrong
  shape is refused here and accepted there. It is visible on a copy whose update
  restates a model-valued field as its own dump: pydantic keeps the mapping, and
  a later `model_dump(exclude_defaults=True)` cannot then reach into it.
- `RuntimeConstants.model_copy(update=…)` validates the copy as a whole:
  a value outside a field's bounds, an update that breaks one of the
  relationships between fields, and a key the snapshot does not declare are
  refused with a `ValidationError`, where pydantic writes the update into the
  copy unchecked. The native runtime reads a snapshot on the assumption that
  it has been validated, and a snapshot that has not been is where a
  difference the reference would raise as an ordinary exception could reach
  Rust as something worse; refusing it at the copy keeps that out. Reachable
  from a host that deliberately builds an invalid snapshot, not from one that
  copies a valid snapshot into another valid one.
- `model_copy(deep=True)` on a model with a free-form mapping field succeeds
  here and raises `TypeError: cannot pickle 'mappingproxy' object` on the
  reference, which deep-copies the mapping it froze. Reachable on
  `RequirementsManifest` and `EvidenceRecord`. `pickle` of one of those models
  is the same story: it round-trips here and raises there.
- A model read back out of a pickle reports every field as supplied, where the
  reference reports the ones the caller supplied. What travels is the whole of
  what the model holds — so a stamp or an identifier the model minted for
  itself comes back as the one that was put away — and reading it back is
  validating it, which is what makes every field supplied. Observable only
  through `model_dump(exclude_unset=True)` on a model that has been through a
  pickle.
- Two messages carrying the same content are equal here whatever their stamps;
  on the reference a difference of stamp is a difference. A message's stamp is
  minted per instance, so comparing two built from the same content compares
  the moment each was built as well.
- A non-finite float in a field the reference declares as a number is refused
  at construction, where the reference stores it and writes `null` when it
  serialises. A native model is built from the document form, and a document has
  no way to carry a non-finite float as far as a number field. Everywhere the
  field takes arbitrary data — a metadata bag, a payload, a schema's properties
  — one is accepted and serialises to the same `null` the reference writes.
- `AttemptLedger.attempts`, `.verifications` and `.declared_deliverables` hand
  back the container the field declares, holding what the ledger currently
  holds. A write into one does not reach the ledger: the ledger is recorded
  through `declare`, `record_attempt` and `record_verification`, which is how
  the runtime itself writes to it.
- A native type embedded in a host's own schema writes the types it names out
  where they are used, where the reference gives each one a name in the
  surrounding document. The class itself is still named, so a response model
  declaring `list[ToolPrecondition]` renders identically; a response model
  declaring `Message` renders its block types inline rather than as five more
  components.
- A deeply nested JSON document that exceeds the interpreter's own recursion
  limit raises there and reads as invalid here. Reachable only through a
  deliverable's schema check on a pathological file.
- `model_dump(exclude_unset=True)` refuses, with a `NotImplementedError`, on a
  value the runtime built rather than a caller. The reference keeps on every
  instance the fields the caller supplied; a native model keeps that record only
  where a caller went through a constructor, a validator or a copy, and a value
  the loop assembled for itself has no caller and so no true answer. It says so
  rather than answering with every field.
- A constructor argument the reference declares as optional and a caller writes
  out as its own default — `None`, or the literal a signature names — counts as
  supplied there and unsupplied here, for `exclude_unset` only. A binding's
  constructor reads its arguments already typed and cannot tell an omitted one
  from one written out; the arguments that name a literal default take `None`
  as their absent value here so the two stay apart wherever they can.
- A dump keyword that reaches into the free-form bag on `ToolContext` — or the
  arguments on `ToolCall` — sees a key whose value will not go through JSON as
  a key holding nothing. Whether the field is there, and which keys are under
  it, is what the keyword decides on, and both of those are read; what is under
  a key the dump then hands back is the live object either way.

## 7. Declaring substitution ready

### Current state

What is declared below is behavioural substitution: the same imports, the
same results, the upstream suite green. It says nothing about where the turn
runs. Today the turn is executed in `crates/protocore-py`, over Python
objects and with the GIL held; `crates/protocore` contains the types,
contracts and pure decisions the turn calls, and cannot run a turn on its
own. A GIL-free turn is a goal, not a fact of this wheel
([`native.md`](native.md), "Current state").

### Criteria

The wheel is a drop-in when:

1. The isolated upstream pytest run (behavioural tests) is green at
   the current `export/UPSTREAM` pin.
2. The named source-shape exceptions are listed, each with a native
   replacement check.
3. The README example (`InMemoryLLMProvider` + `query(engine)`) runs
   unchanged **on the native lane** (the in-memory provider is a native
   class, not a Python `stream_with_tools`).
4. An upstream-produced snapshot of a short in-memory run resumes on
   the native engine and reproduces the next turn’s `LLMRequest`
   messages.

All four hold at the `c326b1a` pin:

1. `export/scripts/run_upstream_tests.py tests` — 2,960 passed, 16
   deselected by exact location, nothing failed, nothing errored, no test
   file or test the wheel cannot load.
2. `export/source_shape_exceptions.toml` names all sixteen, and
   `export/scripts/check_source_shape.py` answers four of the files while
   the fifth is a crate test; the one test with no substitute here says
   why. The substitutes fail when the property does:
   hiding one classified attribute makes the inventory report it by name.
3. The example is extracted from the reference README and run unmodified;
   its output is byte-identical to the reference's.
4. `export/analysis/snapshot_abi.py next-turn` resumes the OTHER
   implementation's snapshot, drives one turn, and writes out every message
   the provider was asked with. Byte-identical in both directions, as is
   the state each side resumes to.

An earlier draft of this list also asked for `await engine.drive()` to
complete a turn without converting events to Python. There is no such
method — not here and not in the reference — so there is nothing to run: a
turn is driven through `query()` or `run()`, which is what criterion 3
exercises. The line is dropped rather than left as a bar nobody can clear.

`python/protocore/__init__.py` therefore says what the package is. The
package is still local and is not published.
