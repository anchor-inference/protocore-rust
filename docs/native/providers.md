# Native port: area `providers`

Pure providers, provider chain, in-memory test adapters.

Written by this area only (`export/owners.d/providers.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/providers.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/providers.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/providers.toml`, `export/gate/log_messages.d/providers.toml`,
`export/gate/gate.d/providers.toml` (its checks) and `export/facade/native.d/providers.toml` (the
names the extension builds for its modules).
