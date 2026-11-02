# Protocore (Rust)

A Rust mirror of
[`protocore`](https://github.com/anchor-inference/protocore):
the same agent loop, the same contracts, and the same `import protocore`
for a Python host.

This repository is **local**. There is no public remote yet. The runtime
has not been translated — what lives here is the export scaffold and the
substitution contract.

> Russian: [`README.md`](README.md) · Export: [`docs/export.md`](docs/export.md) ·
> GIL-free loop: [`docs/native.md`](docs/native.md) ·
> Python substitution: [`docs/substitution.md`](docs/substitution.md)

## Why two languages

The upstream core (`anchor-inference/protocore`) stays the behavioural source of truth. This tree
is a translation that:

1. Runs a turn **without CPython**: no GIL, no GC pauses, no Pydantic,
   no asyncio inside the loop ([`docs/native.md`](docs/native.md)).
2. Installs, via PyO3, *in place of* the upstream wheel: `import
   protocore` stays, in-memory adapters are native classes with the
   same API. A plain Python `ILLMProvider` is a compatibility lane that
   voids the GIL-free guarantee for those calls.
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
| Native loop | in place: contracts, runtime and the turn itself |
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

`InMemoryLLMProvider` and the other in-memory adapters are native
classes with the upstream API (`queue_response`, …). The turn stays
GIL-free. A Python host that must not pay the GIL per event calls
`await engine.drive()` (events go to the native `IEventStream`);
`async for` over `query()` remains the drop-in and takes the GIL at
each yield. Passing your own Python object as the provider is allowed;
that is the compatibility lane.

## License

Mozilla Public License 2.0. A translation of an MPL file is a
Modification; see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
