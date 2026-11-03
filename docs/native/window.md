# Native port: area `window`

The history window: caching, trimming, splitting, persistence.

Written by this area only (`export/owners.d/window.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/window.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/window.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/window.toml`, `export/gate/log_messages.d/window.toml`,
`export/gate/gate.d/window.toml` (its checks) and `export/facade/native.d/window.toml` (the
names the extension builds for its modules).
