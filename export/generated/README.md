# Generated catalogs

These files are extracted from the pinned `protocore-community` tree. They are
inputs to code generators, not hand-edited sources.

| File | Producer | Consumed by |
|---|---|---|
| `runtime_constants_catalog.json` | `export/scripts/extract_rc_catalog.py` | `export/scripts/gen_runtime_constants.py` emits the Rust struct, its defaults, its validation and the declared metadata of every field |
| `community_snapshot.json` | recorded fixture | later QueryEngine resume round-trip |

Re-extract after bumping `export/UPSTREAM` or after a community commit that
touches `protocore/contracts/runtime_constants.py`, then re-run the generator.
A field the catalog knows and the struct does not, or the other way round, is
a drift defect. The Python facade re-exports the native class and carries no
field list, so nothing there is generated.
