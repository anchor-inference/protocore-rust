# Native port: area `rc`

LoopConstants, config, JSON helpers, token estimates, the RC generators.

Written by this area only (`export/OWNERS.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `json_utils` carries the previous translation (2.0.0a3) and is behind the pin.
- `runtime/token_counting.py` of the facade is the pin's file as it is; it imports the native
  estimator from `protocore._native` (`python/protocore/_native.py`, written by hand, this area's).
- `LoopConstants` is built on the model base of the types area without editing it: see
  [types](types.md) for what the base gives (field reads from the instance dict, host-object
  fields, inheritance, `model_copy` without validation).

## Files

Every file this area owns is listed under `[areas.rc]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/rc.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/rc.toml`, `export/gate/log_messages.d/rc.toml`,
`export/gate/gate.d/rc.toml` (its checks) and `export/facade/native.d/rc.toml` (the
names the extension builds for its modules).
