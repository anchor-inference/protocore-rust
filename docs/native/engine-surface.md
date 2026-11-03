# Native port: area `engine-surface`

QueryEngine as a Python object and its surface.

Written by this area only (`export/owners.d/engine-surface.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.
- Its modules in `export/SOURCE_MAP.toml` are `runtime/query` and `runtime/query_engine`
  (their facade files `python/protocore/runtime/{query,query_engine}.py` are this area's):
  the stand-ins the engine's subset runs into are this area's own, so its verdict is NOT
  DONE while one is left, whatever passes. Their Rust is split between the integrator's
  skeleton (`crates/protocore/src/runtime/{query,query_engine}/`) and the turn's areas.

## Files

Every file this area owns matches a pattern of `export/owners.d/engine-surface.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/engine-surface.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/engine-surface.toml`, `export/gate/log_messages.d/engine-surface.toml`,
`export/gate/gate.d/engine-surface.toml` (its checks) and `export/facade/native.d/engine-surface.toml` (the
names the extension builds for its modules).
