# Python drop-in substitution

A host that today does `from protocore.runtime.query_engine import QueryEngine`
must be able to install this project’s wheel instead of
`protocore-community` and keep that line. This file is the ABI the wheel
owes Python. The translation mechanics live in [`export.md`](export.md).

“Seamless” is not a marketing word here. It is a finite list of
observable commitments, checked by running the community test suite
against the wheel.

---

## 1. Install and import

| | community | this project |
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
re-exports the community graph:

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

Collaborators are **whatever Python objects the host already passes**.
They are not required to subclass a Rust type. They must provide the
methods the corresponding community Protocol documents
(`stream_with_tools`, `complete_structured`, `complete_text`,
`count_tokens` on the LLM; `compute_effective_surface` / `get` on the
registry; and so on). Missing methods fail at the call, as today.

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
  message.
- `engine.state` is the `LoopState` enum, compared with `is` / `==` as
  in the tests (`engine.state is LoopState.COMPLETED`).
- `engine.config`, `engine.llm`, `engine.tools`, `engine.events`,
  `engine.hooks`, `engine.skills`, `engine.blobs` remain readable.
- `engine.stop()`, `engine.rearm()`, `engine.snapshot()`,
  `await engine.resume_from_snapshot(snap)`, `engine.run(message)` keep
  their signatures.
- Host-attached attributes used in production (`engine._helpers`)
  survive a turn. Rearm classification (what is preserved vs reset)
  matches community; the inventory is generated from the constructor,
  not maintained as a second handwritten list.

### 2.3 `query(engine)` calling convention

`query` is a **sync** function. On the call, not on the first
`__anext__`, it runs `_reset_per_turn_state` and returns an async
iterator of `TurnEvent`. Making it an `async def` / async generator is a
substitution break: a host that constructs the iterator and later
iterates it would observe the previous turn’s latches.

`QueryEngine.run` remains the async helper that appends, snapshots, and
iterates the private generator.

### 2.4 Types hosts construct

`Message`, `TextBlock`, `ThinkingBlock`, `ToolCall`, `ToolResult`,
`ToolDefinition`, `RuntimeConstants`, `TurnEvent`, `LLMRequest`, and the
rest of the community type system must be constructible with the same
keyword arguments. Frozen / `extra="forbid"` behaviour is preserved.

Hosts and tests call Pydantic methods. The native types implement, at
minimum:

- `model_dump(mode="json" | "python")`
- `model_dump_json()`
- `model_validate(...)` / `model_validate_json(...)`
- `model_copy(update=...)` where community tests use it

`isinstance(obj, Message)` works. `isinstance(obj, pydantic.BaseModel)`
is **not** promised: native types are not Pydantic models. Hosts that
rely on BaseModel specifically (rare; 104 test hits are on our own
types) must use the type itself.

### 2.5 Protocols and typing

`ILLMProvider` and the other `I*` names still import from
`protocore.contracts`. For typing they remain `typing.Protocol` (Python
stubs / shim modules). At runtime they need not be the objects the host
subclasses — community hosts already duck-type.

`@tool` remains a Python decorator. It keeps using `inspect` and
Pydantic `TypeAdapter` on the host’s coroutine. The `Tool` ABC it
produces is acceptable to the native registry.

### 2.6 Snapshot JSON

`snapshot()` returns a `dict` whose keys and value shapes match
community at the pinned revision (`history` is a list of
`Message.model_dump(mode="json")`, `state` is the loop-state value,
latches, usage, compaction, verification, deadline clock, …).

A snapshot produced by community `c326b1a` must resume on the native
engine, and the reverse. This is the cross-process story the core
already advertises; substituting the implementation must not introduce a
second snapshot dialect.

### 2.7 Events

`async for event in query(engine)` yields `TurnEvent` with the same
`type` / `run_id` / `payload` taxonomy. Payload keys used by hosts
(`stop_reason`, `turn_id`, token fields) stay.

---

## 3. What the native loop calls back into Python

Every community Protocol method is a potential GIL acquisition. The
hot path is `ILLMProvider.stream_with_tools`: one Python `__anext__` per
provider delta.

Rules:

- Use `pyo3-async-runtimes` with the tokio runtime the native loop
  already sits on. Do not start a second asyncio loop.
- Hold the GIL only for the Python call and the conversion of that one
  event into a native `ProviderDelta`. Release it while waiting on
  tokio work (compaction, budget math, permission gate).
- Convert errors by **type name and constructor kwargs** so
  `except LLMRateLimitError` in the native loop (and in Python hosts)
  still distinguishes rate-limit from timeout from context-window.
  Raising a generic `PyErr` that the loop cannot classify would collapse
  the recovery taxonomy.
- `count_tokens` is sync in community. Call it as sync, under the GIL.
- `IEventStream` publish is on the streaming path; it must not buffer a
  turn’s events until the turn ends.

In-memory adapters used by tests (`InMemoryLLMProvider.queue_response`,
…) stay Python so the community fixtures keep working. They are shims
over native types, not a second mock framework.

---

## 4. Async and the GIL: failure modes we will test for

These are substitution bugs even if unit tests on a single-threaded mock
pass:

1. **Reset-after-await.** If `query` is accidentally `async def`, a host
   that looks at `engine.state` between the call and the first iteration
   sees the previous turn.
2. **History lost across the boundary.** `append` on a proxy list that
   does not write through.
3. **Provider stream deadlock.** Native code holds the GIL while polling
   a Python async iterator that needs the event loop; or the Python
   iterator tries to call back into a `#[pyclass]` already borrowed.
4. **Dropped deltas.** Batching provider events to save GIL trips
   changes SSE timing. Community tests around stream block segmentation
   will catch some of this; a live SSE host is the rest. Do not batch
   unless a test proves identity.
5. **Snapshot key drift.** A serde rename that community JSON does not
   use. Round-trip fixtures from community snapshots must sit in
   `export/generated/` once phase 6 starts.

---

## 5. mypy and `py.typed`

Community is `py.typed` and mypy-strict for the package. The facade
ships `py.typed` plus stubs that match the public signatures. Hosts that
type-check against community today should type-check against this wheel
without adding `type: ignore` on the load-bearing surface.

Implementation types behind `_native` are not part of that surface.

---

## 6. Declaring substitution ready

The wheel is a drop-in when:

1. The isolated community pytest run (behavioural tests) is green at
   the current `export/UPSTREAM` pin.
2. The named source-shape exceptions are listed, each with a native
   replacement check.
3. The README example (`InMemoryLLMProvider` + `query(engine)`) runs
   unchanged.
4. A community-produced snapshot of a short in-memory run resumes on
   the native engine and reproduces the next turn’s `LLMRequest`
   messages.

Until then `python/protocore/__init__.py` must not claim to be a
replacement, and the package must not be published.
