# Native port: area `policies`

Turn policies and the loop strategies around them.

Written by this area only (`export/owners.d/policies.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/policies.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/policies.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/policies.toml`, `export/gate/log_messages.d/policies.toml`,
`export/gate/gate.d/policies.toml` (its checks) and `export/facade/native.d/policies.toml` (the
names the extension builds for its modules).
