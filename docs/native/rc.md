# Native port: area `rc`

LoopConstants, config, JSON helpers, token estimates, the RC generators.

Written by this area only (`export/owners.d/rc.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `json_utils` carries the previous translation (2.0.0a3) and is behind the pin.
- `runtime/token_counting.py` of the facade is the pin's file as it is; it imports the native
  estimator from `protocore._native` (`python/protocore/_native.py`, written by hand, this area's).
- `LoopConstants` is built on the model base of the types area without editing it: see
  [types](types.md) for what the base gives (field reads from the instance dict, host-object
  fields, inheritance, `model_copy` without validation). `_rs._LoopConstantsProbe`,
  `_rs._InvariantProbe` and `_rs._GroupInvariantProbe` (in `types/model_probe.rs`) show the
  base carrying the 262 fields of `LoopConstants`, `_Invariant.predicate` and
  `GroupInvariant(_Invariant)`; `crates/protocore-py/tests/test_model_base.py` compares them
  with the pin.
- One source of declarations: what `LoopConstants` and the models of `config.py` declare to
  Python comes from the model catalog (`model_catalog.rs`, `gen_model_meta.py`, the types
  area's). `gen_runtime_constants.py` (deferred, a3) is to write the Rust value only.
- Two upstream passes in this area's subset were false and are now `stub`:
  `test_native_active_reports_which_implementation_is_selected` (an identity check on the
  stand-in `_native.estimate_tokens`) and
  `test_the_native_estimator_can_be_switched_off_from_the_environment` (its child Python
  reads `NATIVE_ACTIVE`, computed from that stand-in at import).

## Files

Every file this area owns matches a pattern of `export/owners.d/rc.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/rc.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/rc.toml`, `export/gate/log_messages.d/rc.toml`,
`export/gate/gate.d/rc.toml` (its checks) and `export/facade/native.d/rc.toml` (the
names the extension builds for its modules).
