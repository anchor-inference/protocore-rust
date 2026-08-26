# Changelog

## Unreleased

### Scaffold

- Local repository created as a translation of `protocore-community` at
  `c326b1a` (package `2.0.0a3`).
- Workspace layout: `crates/protocore` (pure Rust), `crates/protocore-py`
  (PyO3 `protocore._native`), `python/protocore` (import facade).
- Export map of 116 community source files, RuntimeConstants catalog of
  524 fields, and the replay helpers under `export/scripts/`.
- Native loop and drop-in wheel are not started.
- GIL-free inner loop is a feature of the mirror: `crates/protocore`
  must not depend on PyO3; Python Protocol adapters are an opt-in
  compatibility lane; in-memory adapters are native, not Python shims.
- Remaining GIL sites are inventoried in `docs/native.md`. Eliminated in
  the crate: history as a native vec (Python proxy), native prompt
  render, native loop logging, `drive()` so a Python host need not
  iterate events. Unavoidable: import / construct / append / read-after.
- Toolchain pin is Rust 1.98.0 (current stable) and edition 2024. The
  previous 1.82 / edition 2021 pin was a conservative starting value,
  not a crate ceiling.
- Workspace crates are current (PyO3 0.29.2, maturin 1.15). Native
  `constants` and `json_utils` export through the extension. RuntimeConstants
  is generated from the 524-field catalog. Community unit tests for json
  utils, types serialization, run status, and `tests/unit/contracts/`
  pass on the isolated wheel.
