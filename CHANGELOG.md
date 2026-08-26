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
