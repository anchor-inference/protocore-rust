# Native port: area `native-provider`

The native OpenAI-compatible provider.

Written by this area only (`export/owners.d/native-provider.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/native-provider.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/native-provider.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/native-provider.toml`, `export/gate/log_messages.d/native-provider.toml`,
`export/gate/gate.d/native-provider.toml` (its checks) and `export/facade/native.d/native-provider.toml` (the
names the extension builds for its modules).
