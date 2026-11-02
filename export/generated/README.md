# Generated catalogs

These files are extracted from the upstream core (`anchor-inference/protocore`) tree at the pin. They are
inputs to code generators, not hand-edited sources.

| File | Producer | Consumed by |
|---|---|---|
| `runtime_constants_catalog.json` | `export/scripts/extract_rc_catalog.py` | `export/scripts/gen_runtime_constants.py` emits the Rust struct, its defaults, its validation and the declared metadata of every field — the description the snapshot states of itself, and per field whether it names a default of its own |
| `upstream_snapshot.json` | recorded fixture | later QueryEngine resume round-trip |

Every other model's declarations are read straight from the module that makes
them, by `export/scripts/gen_model_meta.py`, and spliced into
`crates/protocore-py/src/model_catalog.rs`. Nothing is staged here for those:
there is one producer and one consumer, so a file in between would only be a
place for the two to disagree.

Re-extract after bumping `export/UPSTREAM` or after an upstream commit that
touches `protocore/contracts/runtime_constants.py`, then re-run the generator.
Re-run `gen_model_meta.py --write` after any commit that touches a contract
model's fields, its bounds or its docstring.
A field the catalog knows and the struct does not, or the other way round, is
a drift defect. The Python facade re-exports the native class and carries no
field list, so nothing there is generated.
