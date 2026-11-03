# Native port: area `tools`

Tool registry, retrieval, surface, deferral and the built-in tools.

Written by this area only (`export/owners.d/tools.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/tools.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/tools.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/tools.toml`, `export/gate/log_messages.d/tools.toml`,
`export/gate/gate.d/tools.toml` (its checks) and `export/facade/native.d/tools.toml` (the
names the extension builds for its modules).
