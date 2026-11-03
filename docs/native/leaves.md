# Native port: area `leaves`

Leaf modules: constants, events, runtime/events, budgets, chain parser, dispatch outcome.

Written by this area only (`export/owners.d/leaves.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `constants`, `events` and `runtime::loop_state` carry the previous translation (2.0.0a3) and are
  behind the pin; their `cargo test` cases check the a3 behaviour
  (`crates/protocore/legacy-a3/INVENTORY.md`). `runtime::chain_parser` did not change upstream.

## Files

Every file this area owns matches a pattern of `export/owners.d/leaves.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/leaves.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/leaves.toml`, `export/gate/log_messages.d/leaves.toml`,
`export/gate/gate.d/leaves.toml` (its checks) and `export/facade/native.d/leaves.toml` (the
names the extension builds for its modules).
