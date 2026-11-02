# Native port: area `ports`

Ports and execution: crates/protocore/src/{ports,exec}/**, the lock discipline.

Written by this area only (`export/OWNERS.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `exec::lock::LevelLock` is the one way to take a native lock (`clippy.toml` denies every
  other: std, parking_lot/lock_api raw and guarded, tokio and futures async locks, watch
  borrows); `locks_held()` is what the bridge's `py_enter` asks before taking the GIL.

## Files

Every file this area owns is listed under `[areas.ports]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/ports.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/ports.toml`, `export/gate/log_messages.d/ports.toml`,
`export/gate/gate.d/ports.toml` (its checks) and `export/facade/native.d/ports.toml` (the
names the extension builds for its modules).
