# GIL-free native loop

This is a **feature of the rust mirror**, not a later optimisation of the
Python bindings.

The agent turn runs in `crates/protocore` without the Python interpreter.
No GIL, no CPython GC, no Pydantic, no asyncio inside the loop. A Python
host may still construct the engine and consume events; that is a boundary,
not the architecture of a turn.

How files are translated: [`export.md`](export.md). What the wheel still
owes `import protocore`: [`substitution.md`](substitution.md).

---

## 1. The claim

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
community method names (`queue_response`, …). Community tests and the
README example use this lane. The turn stays GIL-free.

### Compatibility lane (opt-in)

A host may pass a plain Python object that duck-types a community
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
encode/decode, native tool bodies, token budgets.

---

## 6. Tests that lock this in

Once a Rust toolchain exists:

```bash
# the runtime crate must not grow a Python dependency
cargo tree -p protocore
```

That tree must not contain `pyo3` or `pyo3-ffi`.

Drive `query()` from a Rust test with `InMemoryLLMProvider` — no Python
interpreter attached. Community tests that construct
`InMemoryLLMProvider` run against the wheel on the native lane, not by
calling a Python `stream_with_tools`.
