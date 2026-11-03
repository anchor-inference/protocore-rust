# Native port: area `integration`

The integrator: shared files (workspace manifests, every mod.rs that is not an area's package, lib.rs, #[pymodule]), the turn's Rust skeleton (runtime/query, runtime/query_engine), the source map, the legacy tree.

Written by this area only (`export/owners.d/integration.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `crates/protocore/src` has one module per upstream module the crate
  translates (`export/SOURCE_MAP.toml`), plus `ports` and `exec`. Most are
  empty: a doc line naming their source. `constants`, `json_utils`, `events`,
  `runtime::chain_parser`, `runtime::loop_state` and `safety` carry the
  previous translation (2.0.0a3). `constants`, `events`, `runtime::loop_state`
  and `json_utils` are behind the pin, and their `cargo test` cases check the
  a3 behaviour; `chain_parser` and `safety` did not change upstream
  (`crates/protocore/legacy-a3/INVENTORY.md` names the owner of each).
- The rest of the previous translation, the turn included, is in
  `crates/*/legacy-a3/src/`, outside the build; `legacy-a3/INVENTORY.md`
  names the area that ports each file.
- `crates/protocore` depends on neither `pyo3` nor `reqwest` (`cargo tree -p protocore`).

## Files

Every file this area owns matches a pattern of `export/owners.d/integration.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/integration.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/integration.toml`, `export/gate/log_messages.d/integration.toml`,
`export/gate/gate.d/integration.toml` (its checks) and `export/facade/native.d/integration.toml` (the
names the extension builds for its modules).
