# Protocore (Rust)

A Rust mirror of
[`protocore-community`](https://github.com/ascorblack-labs/protocore-community):
the same agent loop, the same contracts, and the same `import protocore`
for a Python host.

This repository is **local**. There is no public remote yet. The runtime
has not been translated — what lives here is the export scaffold and the
substitution contract.

> Russian: [`README.md`](README.md) · Export: [`docs/export.md`](docs/export.md) ·
> Python substitution: [`docs/substitution.md`](docs/substitution.md)

## Why two languages

`protocore-community` stays the behavioural source of truth. This tree
is a translation that:

1. Ships a pure Rust crate for a future native host.
2. Installs, via PyO3, *in place of* the community wheel so a Python
   host substitutes the framework without rewriting adapters.
3. Replays later community commits from a file map, not from memory.

How export works, and why the map matters more than a transpiler:
[`docs/export.md`](docs/export.md). What the wheel owes a Python host:
[`docs/substitution.md`](docs/substitution.md).

## Status

| | |
|---|---|
| Upstream pin | `c326b1a` (`protocore-community`, `2.0.0a3`) |
| Mapped files | 116 |
| RuntimeConstants fields | 524 (catalog already extracted) |
| Native loop | not started |
| Drop-in wheel | not ready, do not publish |

## Layout

```
crates/protocore/       pure library, no PyO3
crates/protocore-py/    cdylib `protocore._native`
python/protocore/       import facade (same package name)
export/SOURCE_MAP.toml  community → native correspondence
export/UPSTREAM         pinned SHA
```

## Substitution (once the wheel exists)

```bash
pip uninstall protocore
pip install dist/protocore_rust-*.whl   # import name stays `protocore`
```

A host still writes:

```python
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.query import query
```

and still passes the Python adapters that satisfy the community
Protocols.

## License

Mozilla Public License 2.0. A translation of an MPL file is a
Modification; see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
