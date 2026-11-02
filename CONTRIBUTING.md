# Contributing

This tree is a **translation** of the upstream core (`anchor-inference/protocore`). Behavioural
changes belong in the upstream core first, then are replayed here. A native-only
behaviour change that upstream does not have is a drift defect unless
it is a typed equivalent (ownership, errors, Send/Sync bounds).

## Before writing Rust

1. Read [`docs/export.md`](docs/export.md) and
   [`docs/substitution.md`](docs/substitution.md).
2. Confirm the file you want exists in `export/SOURCE_MAP.toml`.
3. Preserve upstream identifiers (module, type, function, field).
4. Do not split a file upstream has not split.
5. Do not add PyO3, `Py<PyAny>`, or a GIL acquisition to
   `crates/protocore`. Python belongs in `protocore-py`, at the
   boundary, not inside a turn. See `docs/native.md`.

## Replay an upstream commit

```bash
python3 export/scripts/upstream_status.py
# apply one upstream commit, one native commit
# run the isolated upstream pytest against the wheel
# bump export/UPSTREAM in its own commit
```

## License

Patches are MPL-2.0. Put the Exhibit A notice at the top of every new
source file under `crates/` and `python/`.
