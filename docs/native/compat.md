# Native port: area `compat`

Adapters of host objects to the ports.

Written by this area only (`export/owners.d/compat.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/compat.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/compat.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/compat.toml`, `export/gate/log_messages.d/compat.toml`,
`export/gate/gate.d/compat.toml` (its checks) and `export/facade/native.d/compat.toml` (the
names the extension builds for its modules).
