# GIL-free native loop: the design

## Visibility of engine state to concurrent Python code

The native turn runs on a worker thread while the host's event loop keeps
running, so another task on that loop can read the engine in the middle of a
turn. In the reference that cannot happen inside a synchronous stretch of
the turn: a task switch only happens at an `await`.

The native turn keeps each stretch the reference runs between two `await`s
together. It takes what the stretch needs under the engine lock, releases
it, calls the ports it has to call, and writes every change of the stretch
under one more hold of the lock. A concurrent task therefore sees the engine
as it was before the stretch or after it, never with part of the stretch's
writes applied. What it can see that the reference never shows is the state
before the current stretch while that stretch is already executing: a
history that does not yet carry the message being built, a counter not yet
moved. This difference is accepted. It cannot be removed while the turn
runs off the loop's thread without taking the GIL for the whole turn, which
is what the native turn exists to avoid. Once the turn is ported, the
stretches that call a port between taking their inputs and writing their
result are listed in `docs/substitution.md`, as the scanner of the lock
discipline finds them.

The turn this document describes is the one in `crates/protocore`: a worker
thread of the runtime never takes the GIL, and what the turn needs from Python
objects it asks of the task that consumes it (see [`bridge.md`](bridge.md)). The
text below is the design as first written; where it says a thing is a target,
"Where the port stands" in [`../native.md`](../native.md) says how far it got.

---

## The design

This is meant as a **feature of the rust mirror**, not a later optimisation
of the Python bindings.

In the target design the agent turn runs in `crates/protocore` without the
Python interpreter: no GIL, no CPython GC, no Pydantic, no asyncio inside
the loop. A Python
host may still construct the engine and consume events; that is a boundary,
not the architecture of a turn.

How files are translated: [`export.md`](../export.md). What the wheel still
owes `import protocore`: [`substitution.md`](../substitution.md).

---

## 1. The claim (target)

With default collaborators (native in-memory adapters, and any other
native trait impl), during `query()` / `run()`:

- the crate does not take the GIL
- the crate does not allocate CPython objects for `Message`, `TurnEvent`,
  tool results, or snapshots
- waiting is tokio, not asyncio
- validation/serialisation is serde, not Pydantic

A Rust binary that depends only on `crates/protocore` has **no CPython in
the process**.

`crates/protocore` must never depend on `pyo3`. That is a load-bearing
dependency rule, not a style preference.

---

## 2. What the claim is not

- **Not** “a Python process has no GIL.” `async for event in query(engine)`
  from Python takes the GIL to convert and deliver that one `TurnEvent`,
  then releases it. The loop continues without it.
- **Not** “Python `@tool` functions are free.” Decorating and dispatching a
  host coroutine still needs CPython for that one call. Native tools do not.
- **Not** “you may pass a Python `ILLMProvider` and still be GIL-free.”
  That path exists as compatibility and **voids the guarantee** for every
  method it serves — especially `stream_with_tools`, which is the hot path.

---

## 3. Two lanes

### Native lane (default, the feature)

Collaborators implement native traits. `InMemoryLLMProvider` and the other
in-memory adapters are Rust types, exported to Python as classes with the
upstream method names (`queue_response`, …). Upstream tests and the
README example use this lane. The turn stays GIL-free.

### Compatibility lane (opt-in)

A host may pass a plain Python object that duck-types an upstream
Protocol. The wrapper lives **only** in `protocore-py`. It acquires the
GIL per method. Unmodified enterprise adapters can run this way. It is
not how the loop is written, not how in-memory tests run, and not what
the README advertises.

`crates/protocore` never names `Py<PyAny>`.

---

## 4. Other CPython costs the native lane also drops

These come with the same design, not as a separate project:

| CPython cost | Native lane |
|---|---|
| GIL / no real parallel tool dispatch | tokio tasks, `Send + Sync` collaborators |
| GC pauses over history and large tool results | Rust ownership, no refcount storm |
| Pydantic on every delta / snapshot field | serde |
| asyncio + GIL deadlocks inside the loop | no asyncio in the crate |
| duck-typed Protocol failures at call time | traits, checked at compile time for a Rust host |
| interpreter required to run a turn | a Rust host does not link CPython |

---

## 5. Where Python is still allowed

| Place | Why | GIL? |
|---|---|---|
| `python/protocore/` facade, `typing.Protocol` stubs | import graph and mypy | process start only |
| `@tool` decorator | `inspect` + Pydantic `TypeAdapter` on *host* callables | decoration time; dispatch of that tool only |
| pluggy `HookManager` / hook specs | public in-process Python API | if the host uses it; the loop is driven by the `IHookManager` trait |
| Yielding `TurnEvent` to a Python iterator | Python is the consumer | per event, at the boundary |
| Compatibility-lane Protocol objects | drop-in for existing Python adapters | per method, documented tax |

Do not put Python on: LLM streaming, compaction, permission gate, snapshot
encode/decode, native tool bodies, token budgets, prompt render, loop
logging, or reading `history` to build the next LLM request.

---

## 6. Applied: when a host still meets the GIL

A Rust host that depends only on `crates/protocore` never meets it. Below
is every remaining site for a **Python** host, in the language of a run
rather than of PyO3.

### 6.1 Unavoidable host FFI (rare, not a stream)

These fire because Python asked the engine to do something. They are
once per call, not per token. They cannot be removed while Python is
the process that owns the engine.

| When | What the host wrote | GIL |
|---|---|---|
| Process start | `import protocore` | once, loading the extension |
| Open a run | `QueryEngine(...)` | once |
| Admit the user turn | `engine.history.append(Message(...))` or `run(msg)` | once per append |
| Cooperative cancel from Python | `engine.stop()` | once; the loop then reads an atomic flag **without** the GIL |
| After the turn | `engine.state`, `engine.snapshot()`, `print(engine.history)` | once per access |
| Type-check / mypy / constructing kwargs | facade + stubs | not during the turn |

Do not try to “optimise” these. They are cheap next to a provider
round-trip. Do not let their existence justify GIL on the stream.

### 6.2 Sites we eliminate in this crate (must not land)

These would look like “the loop is native” while still taking the GIL on
the hot path. They are forbidden on the native lane.

| When it would hit | Why it is a trap | What we do instead |
|---|---|---|
| Every LLM request: build messages from `engine.history` | If `history` were a Python `list`, the loop would take the GIL to read it on every provider call | `history` is a native `Vec`. Python `engine.history` is a **proxy**. The turn never locks the interpreter to read or write history. |
| Every `state_snapshot` (after each tool result, compaction, message stop) | Upstream persists snapshots via `IEventStream.emit`. A Python stream adapter would GIL on every persist, including huge history dumps | Default `InMemoryEventStream` is native. A production host that wants GIL-free persist passes a **native** stream (or a later native Redis adapter), not a Python object. |
| Compaction of a large tool result | `IBlobStore.put` on the blob path. A Python store would GIL on the large payload | Default blob store is native. Same rule as the event stream. |
| Every turn: render the system prompt | Upstream uses Jinja2. Calling CPython Jinja2 from the loop is a GIL on every turn, before the first token | Native renderer (`minijinja` or equivalent) over the same `.j2` assets. **No Python Jinja2 fallback** inside the turn. Prompt-string tests are the gate. |
| Every log line inside the loop | `logging_utils` as a Python shim would GIL per warning | The crate logs with Rust (`log` / `tracing`). The Python `logging_utils` shim is facade-only and is never called from `query` / `QueryEngine`. |
| Skill catalog / memory recall / workspace read on the turn | `ISkillStore` / `IMemory` / `IWorkspace` as Python | Default in-memory impls are native. Python objects are the compatibility lane. |
| `count_tokens` before a stream | Python `ILLMProvider.count_tokens` | Native token estimator / native provider method. |

### 6.3 Compatibility lane (host chose Python on a collaborator)

These fire only if the host passed a **plain Python object** as a
Protocol collaborator, a Python `@tool` coroutine, or a Python callable
hook. Each one **voids the GIL-free guarantee for those calls**.

| When | What the host did | GIL |
|---|---|---|
| Every provider delta | Python `ILLMProvider.stream_with_tools` | per delta — this *is* the stream |
| Structured / text completion after the loop | Python `complete_structured` / `complete_text` | per call |
| Every live SSE event the host also forwards | Python `IEventStream.emit` | per event |
| Every snapshot persist | Python `IEventStream.emit` of `state_snapshot` | per tool result |
| Compaction | Python `IBlobStore` | per large blob |
| Tool dispatch | `@tool` on a Python coroutine, or a Python `Tool.run` | per invocation; **parallel** tool dispatch of Python tools serialises on the GIL | 
| `UserPromptSubmit` / `before_run` / typed hooks | Python `IHookManager` or pluggy | per hook, a few times per turn |
| Terminal verify / cache observer | Python callable on `QueryEngineConfig` | once per trigger, not per token |

Unmodified enterprise LiteLLM + Redis-in-Python would sit entirely in
this table. That is a supported way to *boot* the wheel; it is not the
feature. The way off it is native collaborators, not a faster GIL
bridge.

### 6.4 Python iterating the turn (the remaining production trap)

Upstream’s executor does:

```text
async for event in engine.run(user_msg):
    await host_event_stream.emit(...)
```

If a Python host keeps that shape, **every `TurnEvent` takes the GIL**
to become a Python object — text deltas, tool calls, tool results,
`message_stop`. Native LLM and native Redis do not save this: the
iterator itself is the tax.

This is the one remaining GIL on an otherwise native-lane Python host.
It is not required by the loop. Eliminate it with `drive()` (below).
Keep `query()` / `run()` as the drop-in iterator for tests and for
hosts that want in-process events.

---

## 7. Eliminations we take now

Hard rules for the native turn. None of them holds yet for the turn that
runs today in `crates/protocore-py` (see "Current state" at the top): history
is read through the Python proxy, the stop flag through `getattr`, logging
through Python, and there is no `drive()`.

1. **History is a native `Vec`.** The Python sequence API is a proxy
   (`append` / index / iterate take the GIL only in the calling
   Python thread). The loop reads and mutates the `Vec` with a Rust
   mutex / `&mut`, never `Python::with_gil`. A design that stores
   `history` as `Py<PyList>` is a bug in this feature.
2. **Prompt render is native.** Same `.j2` files. If a template needs
   a Jinja2-only construct, change the template or the native renderer.
   Do not call CPython Jinja2 from the turn.
3. **Loop logging is Rust.** `logging_utils.py` is not on the `query`
   call graph.
4. **`stop()` is an atomic flag.** Python `stop()` may take the GIL to
   set it. The loop polls the flag without the GIL.
5. **Production Python entry that does not iterate:** `await
   engine.drive()`. It runs the same turn as `run()`, emits projected
   public events **and** snapshots onto the native `IEventStream`, and
   returns when the turn is terminal. No `TurnEvent` is converted to a
   Python object. SSE consumers subscribe to the stream. `query()` /
   `run()` keep upstream yield semantics and do **not** also emit live
   events onto the stream (the host forwards, as today) — so tests that
   iterate do not double-publish.
6. **Default in-memory stores stay native** (LLM, registry, event
   stream, hooks, skills, blobs). A Python object in any of those slots
   is compatibility-lane and must be obvious at the call site.
7. **In-core tools** (`memory`, `ask_user`, …) are native `Tool` impls
   exported as classes. `@tool` on a host coroutine remains, and is
   compatibility-lane for that dispatch.

After (1)–(7), a Python host that constructs native in-memory (or later
native HTTP / Redis) collaborators and calls `drive()` meets the GIL
only at construction, `history.append`, `drive()` enter/exit, and
whatever it reads afterwards. The turn in between does not take it.

---

## 8. Tests that lock this in

Once a Rust toolchain exists:

```bash
# the runtime crate must not grow a Python dependency
cargo tree -p protocore
```

That tree must not contain `pyo3` or `pyo3-ffi`.

Also:

- Drive `query()` from a **Rust** test with `InMemoryLLMProvider` — no
  Python interpreter attached.
- Upstream tests that construct `InMemoryLLMProvider` run against the
  wheel on the native lane, not by calling a Python `stream_with_tools`.
- A Python test may `engine.history.append(...)` and then `await
  engine.drive()`; that run must not enter `Python::with_gil` between
  enter and return (hooked in the bindings in debug builds, or by
  counting GIL acquisitions around `drive()`).
- `engine.history` implemented as a Python `list` stored on the pyclass
  fails the feature: the loop would GIL to read it. The proxy/Vec split
  is the test.
- Prompt rendering during `drive()` must not import or call `jinja2`.
