# Generated catalogs

These files are extracted from the pinned `protocore-community` tree. They are
inputs to code generators, not hand-edited sources.

| File | Producer | Consumed by |
|---|---|---|
| `runtime_constants_catalog.json` | `export/scripts/extract_rc_catalog.py` | future generator for the Rust `RuntimeConstants` struct, PyO3 accessors, and Python kwargs |

Re-extract after bumping `export/UPSTREAM` or after a community commit that
touches `protocore/contracts/runtime_constants.py`. A field added only in
Rust, or only in Python, is a drift defect.
