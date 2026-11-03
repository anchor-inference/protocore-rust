# Native port: area `prompts`

Prompts and templates (MiniJinja).

Written by this area only (`export/owners.d/prompts.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/prompts.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/prompts.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/prompts.toml`, `export/gate/log_messages.d/prompts.toml`,
`export/gate/gate.d/prompts.toml` (its checks) and `export/facade/native.d/prompts.toml` (the
names the extension builds for its modules).
