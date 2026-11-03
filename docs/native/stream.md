# Native port: area `stream`

Streaming, recovery, resilience.

Written by this area only (`export/owners.d/stream.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/stream.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/stream.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/stream.toml`, `export/gate/log_messages.d/stream.toml`,
`export/gate/gate.d/stream.toml` (its checks) and `export/facade/native.d/stream.toml` (the
names the extension builds for its modules).
