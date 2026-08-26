# Static analysis of protocore-community for a Rust port

Scanned `protocore-community/protocore/` at pin `c326b1a` (109 `.py` files,
~30.8k SLOC / 17.0k LLOC per radon). Tests were not scanned.

There is **no** production tool that statically measures “how long this
holds the GIL”. CPython holds the GIL for (almost) all bytecode; duration
is a runtime fact. What static tools *can* do is rank **complexity**,
**CPU work on the asyncio loop**, and **Python-shaped constructs** that
hurt a line-for-line Rust translation.

## Tools used

| Tool | What it actually measures | GIL? |
|---|---|---|
| **radon** 6.0.1 | Cyclomatic complexity (McCabe), maintainability index, raw SLOC | No. Proxy for “hard to port / hard to test”. |
| **lizard** 1.24.0 | CCN, NLOC, params, clones | Same. Polyglot; useful later to compare `.rs` vs `.py`. |
| **complexipy** 7.0.1 | Cognitive complexity (Sonar / Campbell) | Closest off-the-shelf “will a human fail to translate this function”. |
| **ruff** C901 / PLR091x | Too-complex / too-many branches, returns, args, statements | Overlap with radon. |
| **port_scan.py** (this tree) | AST patterns: CPU in `async def`, nested loops on the loop, `inspect`, dynamic `getattr`, `threading.Lock`, `asyncio.to_thread` | The GIL-relevant layer. Heuristic, not a profiler. |

Not used, and why:

- **py-spy / scalene / gil_load** — runtime, need a live turn. Do that
  later against `drive()` / community pytest, not instead of this.
- **semgrep “blocking in async” packs** — overlap with `port_scan.py`;
  not installed here.
- **vulture** — dead-code, noisy on Protocols/`...` stubs.
- **mypy** — already a community gate; it does not rank port difficulty.

## Headline numbers

| Metric | Value |
|---|---|
| Files | 109 |
| Functions (radon blocks) | 1412 |
| Complexity rank A/B | 1166 / 168 (most of the tree is fine) |
| Rank C / D / E / F | 57 / 12 / 3 / 6 |
| Blocks with CC ≥ 20 / 30 / 50 | 25 / 9 / 5 |
| `async def` / `def` | 228 / 894 |
| Pydantic models / Protocols | 98 / 26 |
| `Any` uses | 326 |
| port_scan hits | 262 (157 high-weight) |
| Cognitive complexity of `_stream_one_assistant_message` | **952** (complexipy) |

Radon maintainability index collapses to `0.0 C` on `query.py` and
`tests_support/adapters.py` — the formula saturates on huge files, treat
it as “this file is the problem”, not as a numeric MI.

## 1. Hard to port (complexity)

These are the functions a mechanical replay will spend days in. Cognitive
complexity (complexipy) is the better human-cost ranking; cyclomatic
(radon/lizard) is the better test-path ranking.

| Function | Cognitive | Cyclomatic (radon) | NLOC (lizard) |
|---|---|---|---|
| `query._stream_one_assistant_message` | **952** | **280 F** | 1408 |
| `query._drive_one_stream` | 135 | 60 F | 325 |
| `tool_dispatch.ToolDispatcher.dispatch` | 102 | 56 F | 475 |
| `query._dispatch_tool` | 98 | 64 F | (in query.py) |
| `QueryEngine.resume_from_snapshot` | 93 | 89 F | 322 |
| `query._hook_matchers_could_match_tool` | 65 | 23 D | 41 |
| `resilience.resilient_transport_call` | 58 | 26 D | 96 |
| `compaction._build_summarisation_units` | 53 | 28 D | 62 |
| `query._query_raw` | 53 | 45 F | 270 |
| `compaction.run_tier2_summarisation` | 51 | 31 E | 125 |
| `chain_parser.parse_chain` | 47 | 26 D | 101 |

`query.py` alone: 7855 NLOC, 102 port_scan hits, 27 ruff complexity
diagnostics. That matches the export rule “do not split until community
does” — and explains why: one function is ~1.4k NLOC / CC 280.

`RuntimeConstants` is 6858 NLOC but **zero** port_scan hits and CC 23 on
the class — it is data, not control flow. Catalog generation is the
right strategy; complexity tools correctly do not panic about it.

Duplicates (lizard `-Eduplicate`) are almost all near-identical branches
inside `query._dispatch_tool` (~9415–9795). Port as shared Rust helpers
*inside* `query.rs`, still one file.

## 2. GIL / event-loop stalls (static heuristic)

All of these run on the asyncio loop unless wrapped in `to_thread`.
They hold the GIL for the duration of the Python work and also stall
*other* runs on the same loop (community already documents this for
snapshots).

### Already known, confirmed

- `QueryEngine._persist_snapshot` → `asyncio.to_thread(self.snapshot)`
  (`query_engine.py:2406`). **The only explicit CPU offload in the
  package.** Snapshot serialisation is CPU-heavy (`model_dump` of full
  history). Native serde on a tokio blocking pool is the rust equivalent;
  do not put it back on the event loop.

### CPU work inside `async def` (46 hits)

Hottest files:

| File | Hits | What |
|---|---|---|
| `tests_support/adapters.py` | 20 | in-memory stores; `model_dump` / json in async writes |
| `runtime/context/compaction.py` | 8 | `model_copy`, `hashlib.sha256`, `json.loads` during tier-1/2 |
| `runtime/query.py` | 5 | dump/validate on the stream path |
| `runtime/tool_dispatch.py` | 5 | result serialisation |
| `runtime/finalization_gate.py` | 3 | `hashlib.sha256` + `workspace.read_bytes` in `_verify_one` |

Compaction hashing and finalization hashing are **pure CPU on the
async path**. In rust they become ordinary functions with no GIL; still
do not run multi-megabyte SHA-256 on the same worker that waits on the
LLM socket without a spawn_blocking if payloads are large.

### Nested loops inside `async def` (84 hits, 80 in `query.py`)

This is `_stream_one_assistant_message` walking history × blocks ×
tools without awaiting. Static signal: long stretches of bytecode
between `await`s. Native code should keep those loops in rust (already
the plan) and **not** re-enter Python per inner iteration.

### Locks (`threading.Lock` / `RLock`)

- `AdaptiveSafetyBand.__init__`
- `ReadDedupCache.__init__`
- `ToolRegistry.__init__`

These exist because community cannot share mutable maps across threads
without the GIL+Lock combo. In rust they become `Mutex`/`RwLock` (or
disappear if the engine is not shared across tasks). They are **not**
the stream GIL; they are “Python chose threads”. Do not wrap them
through PyO3 as `threading.Lock`.

### Not a GIL bug, but flagged

- `finalization_gate._verify_one` → `workspace.read_bytes`: I/O on the
  loop. Native `IWorkspace` impl should be async or `spawn_blocking`.
- `inspect.isawaitable` / `inspect.iscoroutine` in EventBus, HookManager,
  query, loop_strategies: cheap, but they are **Python runtime** checks.
  Rust traits replace them; do not call `inspect` from the native loop.

## 3. Awkward to translate (language shape)

| Pattern | Count | Port note |
|---|---|---|
| `Any` | 326 uses / 97 annotations | `serde_json::Value` / typed enums. Concentrated in metadata dicts. |
| Pydantic `BaseModel` | 98 classes | serde + the `model_dump` façade. Validators (`_validate_semantic_invariants` cognitive 46, `_validate_relationships` 22) are the expensive part, not the fields. |
| Protocols | 26 | native traits. |
| Dynamic `getattr`/`setattr` | 15 | `longfile_convergence` (7), `loop_strategies` (4). Engine attributes poked by name — rust should be real fields, not `getattr`. |
| `inspect` | 7 | `@tool` signature (keep as Python shim); `isawaitable` in the loop (replace with traits). |
| `**kwargs` | 3 | small. |
| `yield from` | 3 | map to rust iterators carefully. |
| `eval`/`exec`/`ctypes`/`multiprocessing` | **0** in the package | good: no “cannot port” escape hatches. |

`@tool` / `inspect.signature` stays a Python shim (already classified).
`HookManager.invoke` dynamic getattr + `isawaitable` is the pluggy shim
path; the loop’s `IHookManager` trait must not copy that.

## 4. What this changes in the rust export

Nothing in the export *rules* is contradicted. The numbers concentrate
work we already named:

1. **`query._stream_one_assistant_message` is the port.** Cognitive 952 /
   CC 280 / 1408 NLOC. Translate in place; do not split the file; do not
   put Python on any inner loop of it.
2. **`resume_from_snapshot` (CC 89) and `ToolDispatcher.dispatch` (CC 56 /
   475 NLOC)** are the next two human-cost spikes after the stream.
3. **Compaction + snapshot** are the GIL/CPU hot path the community
   already tried to offload (`to_thread` on snapshot; hashing still
   inline in compaction). Native: serde + sha2, off the tokio worker
   that owns the LLM stream if the payload is large.
4. **`json_utils` parsers** (cognitive 20–32, several C901) are a
   self-contained CPU island — good rust crate, no PyO3 on the hot path.
5. **`RuntimeConstants` is not a complexity problem** — it is a
   generation problem (524 fields). Tools agree.

## 5. What this does *not* replace

- A live `py-spy --gil` (or scalene) on `drive()` vs `async for query()`
  once the wheel exists. Static analysis cannot see yield-point GIL in
  the PyO3 iterator.
- Exact CPU time of `model_dump` vs sha256 vs nested loops. The scan
  only says they sit on the async path.
- Semantic bugs in the translation. Complexity ≠ incorrectness.

Raw outputs sit next to this file: `port-scan.json`, `radon-*.json`,
`lizard.txt`, `complexipy-top.txt`, `ruff-complexity.json`.
