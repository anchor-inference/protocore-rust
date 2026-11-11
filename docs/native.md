# GIL-free native loop

The agent turn of the pinned upstream core (`export/UPSTREAM`) is being
translated into `crates/protocore`, with `import protocore` served by the
generated facade `python/protocore` over the extension `protocore._rs`.

- The design and its rules: [`native/design.md`](native/design.md).
- How files are translated: [`export.md`](export.md). What the wheel still
  owes `import protocore`: [`substitution.md`](substitution.md).
- Who owns which file: `export/owners.d/<area>.toml`, one fragment per area;
  the gate (`scripts/gate.sh`) checks it, and `export/scripts/check_owners.py --diff <base> --area <area>`
  shows whether a branch stays inside its area.

## Where each area stands

Each area keeps its own page and edits no other; this index does not change
when an area does.

- [`integration`](native/integration.md) — the integrator: shared files (workspace manifests, every mod.rs that is not an area's package, lib.rs, #[pymodule]), the turn's Rust skeleton (runtime/query, runtime/query_engine), the source map, the legacy tree.
- [`ports`](native/ports.md) — ports and execution: crates/protocore/src/{ports,exec}/**, the lock discipline.
- [`contracts-core`](native/contracts-core.md) — data contracts of the core in Rust (25 modules); their Python objects are the types area's.
- [`contracts-stores`](native/contracts-stores.md) — data contracts of the stores in Rust (9 modules); their Python objects are the types area's.
- [`leaves`](native/leaves.md) — leaf modules: constants, events, runtime/events, budgets, chain parser, dispatch outcome.
- [`rc`](native/rc.md) — LoopConstants, config, JSON helpers, token estimates, the RC generators.
- [`bridge`](native/bridge.md) — the bridge: the binding's runtime (rt/**), the log bridge, protocore.native.
- [`prompts`](native/prompts.md) — prompts and templates (MiniJinja).
- [`facade`](native/facade.md) — the facade generator (frozen), the facade's shims and data, the stand-in, the extension's namespaces.
- [`gate`](native/gate.md) — the gate: scripts/gate.sh, the runner and its plugin, scanners, the reference environment, docs index.
- [`types`](native/types.md) — the binding's types: model base, Pydantic emulation, catalog, dataclass emulation, the Python objects of the contracts.
- [`snapshot`](native/snapshot.md) — snapshots and their migration.
- [`tools`](native/tools.md) — tool registry, retrieval, surface, deferral and the built-in tools.
- [`context`](native/context.md) — compaction, request building, wire format.
- [`window`](native/window.md) — the history window: caching, trimming, splitting, persistence.
- [`context-manager`](native/context-manager.md) — the context manager and session compaction.
- [`hooks`](native/hooks.md) — hooks, safety, ingress.
- [`providers`](native/providers.md) — pure providers, provider chain, in-memory test adapters.
- [`compat`](native/compat.md) — adapters of host objects to the ports.
- [`native-provider`](native/native-provider.md) — the native OpenAI-compatible provider.
- [`policies`](native/policies.md) — turn policies and the loop strategies around them.
- [`engine-surface`](native/engine-surface.md) — QueryEngine as a Python object and its surface.
- [`stream`](native/stream.md) — streaming, recovery, resilience.
- [`dispatch`](native/dispatch.md) — tool dispatch, permissions, preconditions, terminal handling.
- [`resume`](native/resume.md) — resume, background work, skills, live control.

## Bisecting the history

Some commits of the translation do not build: a series of three or four commits
changes a type before its users follow, and the commit that fixes the series
builds again. `docs/bisect-skip.txt` lists them, one SHA per line, with a
comment (`#`) above each series that names the commit where the tree builds
again. Skip them all at the start of a bisect:

```sh
git bisect start <bad> <good>
git bisect skip $(grep -v '^#' docs/bisect-skip.txt)
```

The list was made with `cargo check --workspace --all-targets` on each commit,
and holds while the history keeps its SHAs: a rewrite of the range makes it
obsolete. A commit added to the range that does not build goes into the file
with the commit that fixes it.
