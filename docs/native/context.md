# Native port: area `context`

Compaction, request building, wire format.

Written by this area only (`export/owners.d/context.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/context.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/context.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/context.toml`, `export/gate/log_messages.d/context.toml`,
`export/gate/gate.d/context.toml` (its checks) and `export/facade/native.d/context.toml` (the
names the extension builds for its modules).
