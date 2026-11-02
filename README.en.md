# Protocore (Rust)

A Rust mirror of
[`protocore`](https://github.com/anchor-inference/protocore):
the same agent loop, the same contracts, and the same `import protocore`
for a Python host.

This repository is **local**. There is no public remote yet. The contracts
and the runtime are translated, and the wheel substitutes for the upstream
core. The turn currently runs in the PyO3 layer (`crates/protocore-py`)
over Python objects, with the GIL held; a GIL-free turn is the goal of the
architecture, not a property of the current code.

> Russian: [`README.md`](README.md) · Export: [`docs/export.md`](docs/export.md) ·
> GIL-free loop (the goal and where things stand): [`docs/native.md`](docs/native.md) ·
> Python substitution: [`docs/substitution.md`](docs/substitution.md)

## Why two languages

The upstream core (`anchor-inference/protocore`) stays the behavioural source of truth. This tree
is a translation that:

1. Is to run a turn **without CPython**: no GIL, no GC pauses, no
   Pydantic, no asyncio inside the loop ([`docs/native.md`](docs/native.md)).
   That is the goal. Today the turn runs in `crates/protocore-py` over
   Python objects with the GIL held, and `crates/protocore` holds the
   types, the contracts and the pure decisions that turn calls.
   `crates/protocore` does not depend on PyO3, and the gate checks it.
2. Installs, via PyO3, *in place of* the upstream wheel: `import
   protocore` stays, in-memory adapters are native classes with the
   same API. A plain Python `ILLMProvider` is a compatibility lane; its
   calls hold the GIL in the target design too.
3. Replays later upstream commits from a file map, not from memory.

How export works, and why the map matters more than a transpiler:
[`docs/export.md`](docs/export.md). What the wheel owes a Python host:
[`docs/substitution.md`](docs/substitution.md).

## Status

| | |
|---|---|
| Upstream pin | `c326b1a` (`anchor-inference/protocore`, `2.0.0a3`) |
| Rust | 1.98.0, edition 2024 (`rust-toolchain.toml`) |
| Mapped files | 116 |
| RuntimeConstants fields | 524 (catalog already extracted) |
| Native loop | contracts and runtime translated; the turn runs in `crates/protocore-py`, under the GIL |
| Upstream suite | 2,960 passed, 16 source-shape exceptions |
| Drop-in wheel | substitutes; local, not published |

## Layout

```
crates/protocore/       pure library, no PyO3
crates/protocore-py/    cdylib `protocore._native`
python/protocore/       import facade (same package name)
export/SOURCE_MAP.toml  upstream → native correspondence
export/UPSTREAM         pinned SHA
```

## Substitution

```bash
pip uninstall protocore
pip install dist/protocore_rust-*.whl   # import name stays `protocore`
```

A host still writes:

```python
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.runtime.query import query
```

`InMemoryLLMProvider` and the other in-memory adapters are native
classes with the upstream API (`queue_response`, …). `async for` over
`query()` is the drop-in; today the whole turn, not only each yield,
holds the GIL. Passing your own Python object as the provider is
allowed; that is the compatibility lane.

## License

Mozilla Public License 2.0. A translation of an MPL file is a
Modification; see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE). The crates the
extension links keep their own licenses:
[`THIRD_PARTY_LICENSES`](THIRD_PARTY_LICENSES).
