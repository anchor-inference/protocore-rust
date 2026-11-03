# Native port: area `compat`

Adapters of host objects to the ports.

Written by this area only (`export/owners.d/compat.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

A Python object of the host can stand in for every port of the crate
(`crates/protocore/src/ports`): `protocore._rs.compat.port_protocols()` lists
the 38 Protocols of the pin it answers for. The engine is not translated yet,
so the adapters' only driver is the stub engine of the binding's tests.

- **Duck typing.** A method is looked up by name at each call, the way the
  reference calls `self.llm.count_tokens(...)`; nothing is read from the
  object's type.
- **Async methods** run in the consumer's task through the bridge's
  trampoline (`rt::drive::DriveShared::inline`); interrupting the future
  throws `CancelledError` into the host's coroutine, which is then awaited to
  its end. `RunScopedState.cancel_event.wait()` is a separate host task, as
  in the reference (`spawn_host`).
- **Sync methods** go through the trampoline too (the worker waits until the
  consumer's task ran the method, in its context). An object marked
  `protocore.native.thread_safe(obj)` is called on the worker instead, in a
  copy of the consumer's context the drive takes once (on the loop's thread,
  from the consumer task's context, without waiting for the consumer); what
  it writes into a context variable does not reach the consumer. The copy
  belongs to the drive, so drives calling one object at once keep theirs.
- **Exceptions** the host raises come back to the consumer as the same
  object (`rt::host_error`).
- **Streams** (`get_stream`, `subscribe`, `apply`, `stream_with_tools`):
  `__anext__` is called only when the turn asks for the next item - no
  prefetch - and a cancelled `__anext__` finishes before `aclose()` reaches
  the iterator. `stream_with_tools` takes an async iterator or a coroutine
  returning one; items are told apart by `isinstance` against the facade's
  `ProviderDelta` / `LLMStreamEvent`; an unknown first item ends the stream
  with the reference's warning (`protocore.runtime.query`), a later one is
  skipped. `UniformStream` of the crate drops items of the other kind.
- **Lanes.** An instance of a native class registered with
  `compat::native::register_native` takes the native lane (the turn calls the
  crate's implementation, no GIL); a Python subclass overriding some of the
  port's methods, or a method assigned on the instance (`monkeypatch.setattr`),
  takes the partial lane: those methods go to the host, the others stay
  native. A class whose instances take attributes calls
  `OverrideWatch::touched` from its `__setattr__`/`__delattr__`, so a
  monkeypatch made after the object became a port is seen at the next call,
  and undone. Any other object is compat.
- **Values.** Plain values map to their Python kind. A model of the contracts
  crosses through the class the facade binds under the pin's name, read at the
  call: its serde form in, `model_dump_json()` out. While the facade binds a
  stand-in for the class, the call fails with `UnbuiltError` naming it.

`protocore._rs.compat.call_shapes()` lists every call the adapters make (the
Protocol, the method, sync/async/property/iterator, positional arguments,
keywords); `test_compat_shapes.py` binds each to the pin's own signature and
checks that every method of every port is called through one.

## What still waits

- Models without a Python class yet (the facade binds stand-ins): every port
  call carrying one raises `UnbuiltError` until the types area builds it.
  The adapters downcast to native model classes once they exist.
- Types the crate keeps without a serde form cross as `UnbuiltError`:
  `ToolContext`, `ToolDocument`, `RetrievalSettings`, `PendingInterrupt`,
  `EffortRequest`, `TurnContextRequest`, `TurnContext`,
  `LifecycleRegistration`, `LifecycleFailure`, `TurnEvent`,
  `ToolPermissionDecision`, `TokenUsage`, `ContextBundle`, `WorkSpec` (read
  back), a native `LoopConstants` handed to the host.
- `IWorkPool.launch` (a native `WorkHandle` as a Python object),
  `ILifecycleRegistry.register` and `around` (a native handler or
  continuation as a Python callable).
- Native classes register themselves; so far only the stub's
  `_TestNativeTransport` does. The partial adapters exist for
  `IPromptTemplateProvider` and `McpTransport`.

## Tests

`crates/protocore-py/tests/test_compat_*.py`, on a wheel built with the
feature `rt-testing` (`gate` includes it): `_TestEngine` keeps its ports in an
`ArcSwap<Ports>` with a setter per slot, and runs a scripted native turn
against them; `_TestNativeTransport` is a native `McpTransport`.

## Files

Every file this area owns matches a pattern of `export/owners.d/compat.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/compat.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/compat.toml`, `export/gate/log_messages.d/compat.toml`,
`export/gate/gate.d/compat.toml` (its checks) and `export/facade/native.d/compat.toml` (the
names the extension builds for its modules).
