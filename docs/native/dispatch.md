# Native port: area `dispatch`

Tool dispatch, permissions, preconditions, terminal handling.

Written by this area only (`export/OWNERS.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns is listed under `[areas.dispatch]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/dispatch.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/dispatch.toml`, `export/gate/log_messages.d/dispatch.toml`,
`export/gate/gate.d/dispatch.toml` (its checks) and `export/facade/native.d/dispatch.toml` (the
names the extension builds for its modules).
