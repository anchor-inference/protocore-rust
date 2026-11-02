# Native port: area `snapshot`

Snapshots and their migration.

Written by this area only (`export/OWNERS.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns is listed under `[areas.snapshot]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/snapshot.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/snapshot.toml`, `export/gate/log_messages.d/snapshot.toml`,
`export/gate/gate.d/snapshot.toml` (its checks) and `export/facade/native.d/snapshot.toml` (the
names the extension builds for its modules).
