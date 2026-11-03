# Native port: area `contracts-stores`

Data contracts of the stores in Rust (9 modules); their Python objects are the types area's.

Written by this area only (`export/owners.d/contracts-stores.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/contracts-stores.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/contracts-stores.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/contracts-stores.toml`, `export/gate/log_messages.d/contracts-stores.toml`,
`export/gate/gate.d/contracts-stores.toml` (its checks) and `export/facade/native.d/contracts-stores.toml` (the
names the extension builds for its modules).
