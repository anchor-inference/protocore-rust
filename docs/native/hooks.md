# Native port: area `hooks`

Hooks, safety, ingress.

Written by this area only (`export/owners.d/hooks.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `safety` (and `runtime::chain_parser`, the leaves area's) did not change upstream since a3.

## Files

Every file this area owns matches a pattern of `export/owners.d/hooks.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/hooks.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/hooks.toml`, `export/gate/log_messages.d/hooks.toml`,
`export/gate/gate.d/hooks.toml` (its checks) and `export/facade/native.d/hooks.toml` (the
names the extension builds for its modules).
