# Contributing

This tree is a **translation** of the upstream core (`anchor-inference/protocore`). Behavioural
changes belong in the upstream core first, then are replayed here. A native-only
behaviour change that upstream does not have is a drift defect unless
it is a typed equivalent (ownership, errors, Send/Sync bounds).

## Before writing Rust

1. Read [`docs/export.md`](docs/export.md) and
   [`docs/substitution.md`](docs/substitution.md); for what is native and what
   is accepted to differ, [`docs/native.md`](docs/native.md) and the page of the
   area under [`docs/native/`](docs/native/).
2. Confirm the file you want exists in `export/SOURCE_MAP.toml`.
3. Preserve upstream identifiers (module, type, function, field).
4. Do not split a file upstream has not split.
5. Do not add PyO3, `Py<PyAny>`, or a GIL acquisition to
   `crates/protocore`. Python belongs in `protocore-py`, at the
   boundary, not inside a turn. See `docs/native.md`.
6. Every public item of `crates/protocore-openai` carries a doc comment
   (`#![warn(missing_docs)]` is on there). The other crates are documented where
   they are not self-evident; do not add a link to an item that is private or
   not in scope.

## Checks before you push

```bash
cargo fmt --check
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p protocore -p protocore-openai
scripts/gate.sh          # the whole gate: clippy, golden files, the upstream suite on the wheel, the bench
scripts/unit_gate.sh <area>   # one area, while you work on it
python3 scripts/check_doc_links.py   # every relative link and anchor of the Markdown files
```

`docs/native/gate.md` says what each line of the gate block means and which
nodes may fail. A change may not turn a passing upstream node into a failing one;
a new difference from the pin is either removed or listed as an accepted
deviation with the owner's decision and a substitute test.

Docs (`README.md`, `README.en.md`, `docs/migration.md`, `CHANGELOG.md`) carry
numbers: take each from a file or a log of the gate, and say which.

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
