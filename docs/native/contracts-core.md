# Native port: area `contracts-core`

Data contracts of the core in Rust (25 modules); their Python objects are the types area's.

Written by this area only (`export/owners.d/contracts-core.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `protocore::contracts::tool_roles` (`crates/protocore/src/contracts/tool_roles.rs`) is the
  whole module in Rust; its Python object is the types area's (see [types](types.md)).
  A change of its Rust API changes `crates/protocore-py/src/types/tool_roles.rs` too: ask the types area.

## Files

Every file this area owns matches a pattern of `export/owners.d/contracts-core.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/contracts-core.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/contracts-core.toml`, `export/gate/log_messages.d/contracts-core.toml`,
`export/gate/gate.d/contracts-core.toml` (its checks) and `export/facade/native.d/contracts-core.toml` (the
names the extension builds for its modules).
