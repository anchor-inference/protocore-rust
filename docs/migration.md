# Moving from `protocore` to `protocore-rust`

`protocore-rust` installs the same top-level package, `protocore`, at the same
version (`2.0.0a26`). A host changes the distribution it installs, not its
imports. This page says what to expect, how to check your own code before you
switch, and how to go back.

## 1. What stays the same

- Every module of the pin imports: 170 of 170 (the pin's 169 and
  `protocore._native`). `from protocore.runtime.query_engine import QueryEngine`,
  `from protocore.runtime.query import query, resume`, the contract types, the
  in-memory adapters and the tool decorator are the same names with the same
  signatures.
- The unchanged upstream suite of the pinned commit passes on the wheel: 4 878 of
  4 915 nodes (see section 3 for the other 37).
- Event taxonomy (`type`, `run_id`, `payload`), the order of events, and the text
  the model is asked with. A snapshot written by `protocore` resumes on this
  wheel, and the other way round, and the next request to the model carries the
  same messages. The gate holds this by a snapshot corpus (148 payloads) and
  1 544 recorded snapshot cases from the pin. Snapshots differ between the two only
  in what is time- or random-valued (timestamps, ids).
- Pydantic stays a dependency; `model_dump`, `model_validate`, `model_copy` and
  the JSON schema of the types work as on the pin.
- Python `ILLMProvider` implementations, tools, hooks, stores and policies you
  wrote keep working. They run on the event loop's thread, in the task that
  consumes the turn. A provider written in Python is the compatibility lane:
  one call into Python per streamed delta.

What changes is where the turn runs: in Rust, on a runtime of its own, with the
event loop released between events. See [`../README.en.md`](../README.en.md),
"Performance" and "Environment variables".

## 2. What refuses loudly

A difference is either gone (fixed to match the pin) or accepted and loud. Nothing
is meant to differ silently; if you find a silent difference, it is a defect.

| You do | You get |
|---|---|
| use a name of the pin that has no native translation (internal helpers, the turn-policy classes the native turn applies itself; 394 names once all 170 modules are imported) | `protocore._rs.UnbuiltError` (a subclass of `NotImplementedError`), naming the object. `protocore._rs.unbuilt_names()` lists all of them; `unbuilt_hits()` counts the touches. |
| replace a part the native turn calls directly (a tier function of the context manager, `fire_lifecycle`, `estimate_request_prompt_tokens`, a method of the engine's context manager other than its compaction) | `UnbuiltError` at the replacement or when the next turn opens |
| change a `dict` or `list` nested *inside* a value the engine holds in place | `UnbuiltError` naming it; assign a changed copy instead |
| assign to an engine attribute the native state cannot hold | `UnbuiltError` naming the slot; nothing is stored |
| write to `InMemoryBlobStore._store` or `InMemoryEventStream._streams` | `TypeError` (they are read-only views of the native adapters) |
| put a value into a snapshot that JSON or the pin's schema cannot take (a float outside the finite set, an integer beyond `i64`) | `TypeError`, `OverflowError` or `SnapshotError`, naming the field ([`native/snapshot.md`](native/snapshot.md)) |
| use `socks5` proxies with `NativeOpenAICompatibleProvider` | the request fails; use the Python provider for such a proxy |
| call `inspect.getsource` on a native method of the engine | `TypeError`: a native method has no Python source |

## 3. Accepted deviations

The full list, with the reason for each, is the section "Deviations from the pin
that are accepted" of [`native.md`](native.md); the area pages under
[`native/`](native/) have a "Known differences" part each. The ones a host is most
likely to meet:

- **A task on the loop sees the engine between the stretches of a turn,** never half
  of one, but it can see the state *before* the stretch that is currently running
  (a history without the message being built). The pin cannot show that, because
  its stretches never yield.
- **An async iterator of the native turn is not an async generator:**
  `inspect.isasyncgen` is false and there is no `asend` or `athrow`.
- **Order of host calls in a `gather`:** the branches of a parallel tool round are one
  host task per call, so `asyncio.current_task()` differs between two calls of one
  branch, and the host sees the calls of different branches in a different order.
- **Sets** reach tool metadata as sorted lists. `classified_reason` of the terminal
  error event is always a string.
- **A replaced tier of the context manager that returns** is not carried: the pass works
  on its own copy. One that raises is carried in full, as on the pin.
- **Tests that read the pin's source text** (29 nodes, `source_shape`) and the 7 nodes
  that call `inspect.getsource` on a native method (`excepted`) cannot judge the wheel.
  The 7 and 21 of the 29 have a substitute test that checks the same property
  (`export/source_shape_exceptions.toml`, `export/gate/native_exceptions.d/`); the
  other 8 (`tests/unit/runtime/test_history_run_boundary.py` and
  `test_injected_message_origin.py`) have none yet, and the gate's `source_shape` check
  is red for that reason.
- **Rust's Unicode tables** for case folding and `\s` under `IGNORECASE`; the
  stemmers are checked against golden files recorded on the pin.
- **The native OpenAI provider** uses the system TLS roots, not `certifi`'s; it has no
  write or pool timeout ([`native/native-provider.md`](native/native-provider.md)).

The one node that still stops on a stand-in (`stub`) monkeypatches a private
attribute of `QueryEngine` (`_tool_dispatcher`) and is counted, not hidden.

## 4. Check your own code before you switch

Run your own test suite twice, once per implementation, in two environments, and
compare the results.

```bash
# the reference
uv venv .venv-ref && uv pip install -p .venv-ref protocore==2.0.0a26 pytest pytest-asyncio
# the wheel
uv venv .venv-rust && uv pip install -p .venv-rust protocore-rust pytest pytest-asyncio
# add your own dependencies to both, then
.venv-ref/bin/python  -m pytest your_tests -q   > ref.log  2>&1
.venv-rust/bin/python -m pytest your_tests -q   > rust.log 2>&1
```

A test that fails only on the wheel, with `UnbuiltError` in its traceback, touches
one of the names in section 2. Anything else that differs is a defect worth a
report: keep the test, the two logs and the output of

```python
import protocore, protocore._rs
print(protocore.__file__, protocore._rs.__file__, len(protocore._rs.unbuilt_names()))
```

To watch for stand-ins in a running service, log
`protocore._rs.unbuilt_hits()` (it only moves when something touched a stand-in)
and `protocore._rs.runtime_info()` (`drives_native` against `drives_total` shows how
many turns ran on the native engine).

Tips for the first runs:

- A host that forks (gunicorn, a preloaded server) is fine: the runtime is built at
  the first turn, in the process that runs it, and rebuilt in a child.
- Set `PROTOCORE_TOKIO_WORKERS` if your container limits CPU below the number of
  cores the process sees. The default is `min(CPUs, 4)`.
- Keep a Python provider while you migrate, and switch to
  `NativeOpenAICompatibleProvider` as a second, separate step: the call site is
  one line.

To reproduce the compatibility figures of the README yourself (pinned checkout,
two environments, the comparison per area), run `scripts/gate.sh`; the block it
prints is described in [`native/gate.md`](native/gate.md).

## 5. Rolling back

The two distributions are interchangeable at the same version, so rollback is a
reinstall; no data changes shape.

```bash
pip uninstall protocore-rust
pip install protocore==2.0.0a26
```

Snapshots written while the wheel was installed resume on `protocore`; snapshots
written by `protocore` resume on the wheel. Do not keep both installed at once:
both own the package `protocore`, and the last writer wins.
