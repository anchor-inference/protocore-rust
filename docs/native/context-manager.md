# Native port: area `context-manager`

The context manager and session compaction.

Written by this area only (`export/OWNERS.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns is listed under `[areas.context-manager]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/context-manager.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/context-manager.toml`, `export/gate/log_messages.d/context-manager.toml`,
`export/gate/gate.d/context-manager.toml` (its checks) and `export/facade/native.d/context-manager.toml` (the
names the extension builds for its modules).
