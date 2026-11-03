# Native port: area `bridge`

The bridge: the binding's runtime (rt/**), the log bridge, protocore.native.

Written by this area only (`export/owners.d/bridge.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `rt::gil::py_enter` is the one way the binding takes the GIL; it refuses while a native
  lock is held (`protocore::exec::lock::locks_held`, the ports area's). Its signature is
  used by the types area (`types/pydantic.rs`): a change of it is announced to them.

## Files

Every file this area owns matches a pattern of `export/owners.d/bridge.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/bridge.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/bridge.toml`, `export/gate/log_messages.d/bridge.toml`,
`export/gate/gate.d/bridge.toml` (its checks) and `export/facade/native.d/bridge.toml` (the
names the extension builds for its modules).
