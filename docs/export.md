# Export of the upstream core into Rust

This is the operational contract for turning
[the upstream core](https://github.com/anchor-inference/protocore) into this repository, and
for replaying every later upstream commit without a second archaeology
pass.

The Python package remains the **behavioural source of truth**. This tree is
a **translation**, not a fork of product policy. A drift that cannot be
explained as a typed equivalent of an upstream change is a bug in the
export, not an improvement.

Pinned upstream: see [`export/UPSTREAM`](../export/UPSTREAM)
(`c326b1a`, package `2.0.0a3`). File correspondence:
[`export/SOURCE_MAP.toml`](../export/SOURCE_MAP.toml) (116 source files).

---

## 1. What “export” means

Export is not a one-shot dump of Python into `.rs` files. It is a
repeatable pipeline with four outputs:

1. **A pure Rust crate** (`crates/protocore`) that is to run a turn
   **without CPython**: no GIL, no GC pauses, no Pydantic, no asyncio.
   That is the goal of the mirror — see [`native.md`](native.md). The crate
   holds the types, the contracts and the turn (`runtime/query`) over ports
   it does not implement, and does not depend on PyO3; the binding supplies
   the tokio runtime and the Python-side ports, and a worker thread of that
   runtime never takes the GIL.
2. **A PyO3 extension** (`crates/protocore-py`, module `protocore._rs`)
   plus a Python facade (`python/protocore/`) that is a **drop-in** for the
   upstream import graph. A Python host substitutes the framework by
   installing this wheel instead of the upstream wheel. Default
   collaborators are native types exported as Python classes; the turn
   they take part in runs in `crates/protocore`.
   Details:
   [`substitution.md`](substitution.md) and [`native.md`](native.md).
3. **A source map** that says, for every upstream file, where its Rust,
   facade, and binding counterparts live, and whether the file is native,
   generated, a Python shim, a barrel, or an asset.
4. **A replay playbook** so a later upstream commit is classified and
   applied in minutes, not re-designed.

PyO3 exists so a Python host can *drive* the native crate, not to put Python
on the inner loop. The loop lives in `crates/protocore` (`runtime/query`) and
the binding runs it on worker threads that never take the GIL; what it needs
from Python objects it asks of the task that consumes the turn
([`native/bridge.md`](native/bridge.md)). A rewrite that only wraps upstream
adapters under the GIL is not the goal.

---

## 2. Hard constraints

- **Isomorphic module tree.** `protocore/runtime/query.py` translates to
  `crates/protocore/src/runtime/query.rs` and is imported from Python as
  `protocore.runtime.query`. Do not split, merge, or rename a file until
  upstream does. `query.py` is ~11k lines; that is a correspondence cost
  we accept.
- **Preserve upstream identifiers.** Module names, type names, function
  names (including a leading `_`), struct fields, and enum variant spellings
  stay greppable across both trees. Idiomatic Rust lints
  (`non_camel_case_types`, `non_snake_case`) are allowed at the boundary;
  a rename that makes an upstream hunk unrecognisable is not.
- **No PyO3 in the runtime crate; a GIL-free inner loop as the goal.**
  `crates/protocore` never depends on PyO3 (`cargo tree -p protocore`,
  checked by `scripts/gate.sh`). The turn runs there without the
  GIL, on the runtime the binding owns. Default
  collaborators are native trait impls. A Python Protocol object is an
  opt-in compatibility lane in `protocore-py` only, and its calls hold
  the GIL in the target design too. See [`native.md`](native.md).
- **`query(engine)` stays a sync function** that resets per-turn state at
  the call and returns an async iterator. It is not an async generator.
  Hosts and tests depend on the reset happening before the first
  `__anext__`.
- **Snapshot JSON is a substitution ABI.** `QueryEngine.snapshot()` /
  `resume_from_snapshot()` must round-trip an upstream snapshot. A host
  that stored a run on the Python core must be able to resume it on the
  native core (and the other way around) without a migration.
- **No planning metadata** in this repository’s source, tests, docs
  shipped with the crate, or commit messages. This file describes the
  export on its own terms.
- **MPL-2.0, file-level copyleft.** Translation of an MPL file is a
  Modification. Every derived `.rs` / `.py` file carries the Exhibit A
  notice; `LICENSE` and `NOTICE` ship with the source.

---

## 3. Layout

```
protocore-rust/
├── crates/protocore/          # pure Rust library, no PyO3
├── crates/protocore-py/       # cdylib: protocore._rs
├── python/protocore/          # import-path facade (the drop-in)
├── export/
│   ├── UPSTREAM               # pinned upstream SHA
│   ├── SOURCE_MAP.toml        # 1:1 file correspondence
│   ├── generated/             # catalogs extracted from upstream
│   └── scripts/               # map / catalog / replay helpers
└── docs/
    ├── export.md              # this file
    ├── native.md              # GIL-free loop (the rust-mirror feature)
    └── substitution.md        # Python drop-in contract
```

Why two crates plus a facade, not one `cdylib` that *is* the library:

- A later Rust host (CLI, service, embedding) must not drag CPython.
- The facade is where Python-shaped seams live (`@tool`, pluggy hook
  specs, `typing.Protocol` stubs) without contaminating the native crate.
- Maturin can evolve the extension layout without rewriting the runtime.

---

## 4. File kinds

Every upstream file is one of:

| kind | Meaning | How a later upstream patch is replayed |
|---|---|---|
| `native` | Behaviour lives in Rust. PyO3 exports it. | Translate the hunk in the mapped `.rs` file, same function names. |
| `generated` | Produced from `export/generated/*`. | Re-extract the catalog, regenerate, do not hand-edit the struct. |
| `python-shim` | Stays Python because it *is* Python (inspect, pluggy, logging, in-memory test adapters). | Copy the file into `python/protocore/...`. Keep a native module only if a Rust host needs the same behaviour. |
| `barrel` | `__init__.py` re-exports. | Update `mod.rs` and the thin Python re-export together. |
| `asset` | Templates, `py.typed`. | Copy bytes. Jinja templates stay byte-identical. |

Current counts at pin `c326b1a`: **92 native, 11 barrel, 5 python-shim,
7 asset, 1 generated** (116 files). Regenerated by
`python3 export/scripts/gen_source_map.py --write`.

Python-shaped seams (shims), on purpose — they do **not** sit on the
inner-loop hot path:

- `tools/decorator.py` — `inspect.signature` + Pydantic `TypeAdapter` on
  *host* callables. Runs at decoration time. Dispatch of a Python `@tool`
  still needs CPython for that one call; native tools do not.
- `hooks/specs.py`, `hooks/manager.py` — pluggy hookspecs and the
  in-process `HookManager`. The loop is driven by the native
  `IHookManager` trait; in-memory impl is native.
- `logging_utils.py` — stdlib logging at the facade.
- `runtime/token_counting.py` — the pin's file as it is. It imports the
  native estimator from `protocore._native` exactly as the pin does, and its
  own Python estimator stays the specification the native one is compared
  with (`test_token_counting_parity.py`); the crate translates the module as
  well, for the native modules that call it.

The test support (`tests_support/__init__.py`, `adapters.py`, `runtime.py`)
is the pin's Python, byte for byte (`pin_python_modules` of the providers
fragment): a host subclasses the in-memory adapters and reaches into their
state, which only the pin's own classes hold as the pin does. The crate
translates them all the same, for its own tests and for the extension's
private native twins (`protocore._rs._testing`) on which the engine's tests
and the benchmark run the native turn.

Generated, on purpose:

- `contracts/runtime_constants.py` — 524 fields. Extracted to
  `export/generated/runtime_constants_catalog.json`. The Rust struct,
  serde, its validation and the declared metadata every field advertises
  (`model_fields`, `model_json_schema`) all come from this catalog.
  Adding a field in upstream is “re-extract + regenerate”, not a 524-way
  dual-write. The Python facade re-exports the native class and is not
  generated: it holds no field list to drift.

---

## 5. Identifier and type rules

These exist so `git show` on an upstream commit is mechanically
actionable.

1. **Same path suffix.** `runtime/context/budgets.py` ↔
   `runtime/context/budgets.rs`.
2. **Same function name.** `_reset_per_turn_state` stays
   `_reset_per_turn_state` (`pub(crate)` as needed).
3. **Same field name on the wire and on the struct.**
   `model_context_window`, not `modelContextWindow` and not
   `model_ctx_win`.
4. **Same enum *value* strings.** `LoopState.PENDING` serialises as
   `"pending"` today; keep the wire value even if the Rust variant is
   spelled `Pending` internally. Prefer keeping the Python spelling when
   it is a legal Rust identifier.
5. **Pydantic models become serde structs** with a PyO3 class that
   implements the methods hosts actually call: constructor kwargs,
   attribute access, `model_dump` / `model_dump_json` /
   `model_validate` / `model_validate_json` / `model_copy`, frozen
   assignment errors, `extra="forbid"`. 104 upstream tests mention
   `model_dump` / `model_validate` / `BaseModel`.
6. **Protocols are native traits first.** The crate defines `LlmProvider`
   and the rest; default impls are native. On the Python side the names
   remain `typing.Protocol` for mypy. A *plain Python object* as a
   collaborator is the compatibility lane in `protocore-py` (`Py<PyAny>`
   wrapper), not the type the loop is written against.
7. **Do not introduce a second configuration object.** Every tunable
   remains a `RuntimeConstants` field, generated from the catalog.

---

## 6. The PyO3 substitution seam

See [`substitution.md`](substitution.md) for the host-facing contract
and [`native.md`](native.md) for the GIL-free feature. Rules that
affect export:

- Distribution name: `protocore-rust`. **Import name: `protocore`.**
  Installing this wheel is how a host substitutes the framework.
- `query` / `QueryEngine` / `QueryEngineConfig` / `TurnEvent` /
  `RuntimeConstants` / the `I*` names / `@tool` / in-memory adapters are
  the load-bearing surface. If those imports resolve and behave, a host
  does not need to know the loop is native.
- Default collaborators are **native types exported as PyO3 classes**.
  A plain Python Protocol object is the compatibility lane only. With native
  collaborators the turn does not call back into Python (native `tracing`
  records reach Python `logging` through the loop's queue); with a plain Python
  object it calls into it, in the task that consumes the turn.
- Python iterating `TurnEvent`s takes the GIL at each *yield* and releases
  it, and nothing holds it across LLM I/O, compaction, or native tool
  dispatch. A change that moves work into `crates/protocore` must not
  bring the GIL with it.
- The turn waits on a tokio runtime that the binding owns
  (`crates/protocore-py/src/rt/runtime.rs`); `crates/protocore` creates none.
  A Python provider is a compatibility lane whose calls run Python; do not
  design the native loop around it.
- `engine.history` must support `engine.history.append(Message(...))`
  and later reads of the same object. In the design it is a native `Vec` behind a
  Python proxy (see [`native/design.md`](native/design.md)), and storing a `PyList` and walking it from the loop is a GIL
  regression. A copied `Vec` that is not written back breaks the documented
  README and the tests.
- `engine.drive()` does not exist. `query()` / `run()` are the drop-in
  iterators; an entry point that runs a turn without paying the GIL per
  event is not provided ([`native.md`](native.md)).
- Callable config hooks (`pre_terminal_self_verify_trigger`,
  `pre_dispatch_terminal_verify_trigger`, `cache_observer`) default to
  native/`None`. A Python callable is compatibility-lane; it takes the GIL at that hook only.

---

## 7. Tests as the portability gate

Upstream tests are **not rewritten into Rust first**. They *are* the
substitution suite.

Run them against this wheel in an isolated environment that does **not**
have the upstream `protocore/` package on `sys.path`:

```text
maturin build --release
python -m venv /tmp/protocore-native
/tmp/protocore-native/bin/pip install dist/*.whl pytest pytest-asyncio
/tmp/protocore-native/bin/pytest /path/to/protocore/tests
```

Two classes of upstream tests will not pass unmodified, and that is
expected:

| class | examples | what we do |
|---|---|---|
| **Behavioural** | almost all of `tests/unit/runtime/`, contract tests, constructible smoke | must pass against the wheel; this is the gate |
| **Source-shape** | `tests/test_core_import_boundary.py` (AST-walks the upstream tree), `tests/unit/runtime/test_rearm_state_inventory.py` (`inspect.getsource` of `QueryEngine.__init__`), a handful of `getsource` tests | tracked as a named exception list; replaced by native lints + an attribute-inventory generated from the constructor, not silently skipped |

`test_core_import_boundary.py` is bound to `Path(__file__).parents[1] /
"protocore"` — the *upstream checkout*, not the installed package. Running
it from the upstream tree while the wheel is installed would give a
false pass. The compat harness must either skip it or point it at
`python/protocore/` plus a Rust-side “no `protocore_*` crate deps” check.

While the export is partial, a name the wheel does not build yet is a
stand-in from `protocore._rs` (`_Unbuilt`) that raises
`protocore._rs.UnbuiltError` when used, so every module and every conftest
imports and nothing is left out of a run by guessing: a test that reaches a
stand-in is counted as `stub` by the exception it raised.

Which names the extension builds is not written in the generator. Each area
lists its own in `export/facade/native.d/<area>.toml`
(`names = ["protocore.<module>.<Name>", …]`); `gen_facade.py` merges the
fragments and imports those names from `protocore._rs` instead of binding a
stand-in, and refuses a name listed twice, a name the pin does not bind at top
level, a name the facade copies verbatim (a Protocol, ABC, exception, Enum or
typing alias), and two names that would share one short name in the flat
`protocore._rs`. Two paths of the package are written by hand and are neither
generated nor compared by `gen_facade.py --check`: `_native.py` (the
accelerator the pin imports when it is installed) and `native/` (the entry
points of the native turn). The gate's wheel checks import them from the
installed package.

The gate itself:

```bash
python3 export/scripts/run_upstream_tests.py                    # tests/ at the pin
python3 export/scripts/run_upstream_tests.py tests/unit/prompts # part of it
GATE_FRESH=1 python3 export/scripts/run_upstream_tests.py       # ask the pin and build the wheels again
```

- The tests come from the git checkout of the pinned commit (§8). Paths are
  relative to the upstream root.
- The reference (the pinned package, installed from that checkout) and the
  wheel run in two fresh venvs built from `export/gate/requirements.lock` on
  the interpreter of `export/gate/reference_env.toml`.
  The lock is made by `export/scripts/gen_requirements_lock.py` from
  `requirements.base.lock` (the pin's `uv export`) and
  `requirements.variants.toml` (the packages another version replaces from
  CPython 3.15, with the index's hashes); the gate runs its `--check`, and
  `--pypi` compares the variants' hashes with the index's. On the whole suite
  the reference must give 4 813 passed, 139 skipped, 0 failed, 0 errors;
  otherwise the wheel is not compared.
- Before the suite, the runner checks what the wheel venv imports: the
  wheel's `protocore`, its `_rs` shared object (sha256 against the wheel's
  RECORD), no `_native*.so`, the facade's `protocore._native`, every facade
  module. `_gate_plugin.py` checks again at the start and end of the
  session that no `protocore` module came from the pinned checkout.
- Every reference node gets one wheel outcome — passed, failed, error,
  skipped, `stub` (an `UnbuiltError` in the exception's chain, or in the
  collection error of its file or directory) or missing; the two sets of
  node ids are compared, and the results are grouped by the areas of
  `export/gate/subsets.d`. A pass during which a stand-in was used is
  `stub`. A pass during which the test read the pinned checkout's sources
  or the facade's `.py` files, or ran `git`, is `source_shape`: it is counted
  per area on its own line and is not a pass of the wheel (the plugin sees
  the reads through an audit hook; see `_gate_plugin.py`).
- The run ends with one block and `PASS`, `RED` (the wheel does not pass yet,
  but nothing is missing or extra, every module imports and every collection
  error is an `UnbuiltError`) or `FAIL`; the exit code is 0, 3 or 1.

---

## 8. Replay playbook (later upstream commits)

This is the whole point of the map.

The scripts never read the upstream checkout's working tree. `export/UPSTREAM`
names the checkout (`path=`) and the pin (`commit=`); every generator and the
test gate read a git checkout of exactly that commit, a detached worktree at
`export/pinned/<sha>/` (ignored by git), whatever the checkout has checked out.
`path=` is relative to the main checkout of this repository (the directory
holding its `.git`), so a linked worktree parked anywhere finds the same
upstream checkout. `PROTOCORE_UPSTREAM=<dir>` points at another checkout and
`PROTOCORE_UPSTREAM_REV=<sha>` reads another commit for one run — the way to
check the commit a replay step is about to absorb. `PROTOCORE_PINNED_DIR=<dir>`
keeps the pinned checkouts somewhere other than `export/pinned/`, so several
worktrees can share one (it is only read, and is checked against the commit
before every use).

1. `python3 export/scripts/upstream_status.py`
   prints `pin..HEAD` of the checkout, with renames detected, and tags every
   touched file with its SOURCE_MAP kind.
2. Apply commits **in order**, one upstream commit per replay commit
   here, so `git log` stays comparable.
3. Per kind:
   - `generated` — re-run `extract_rc_catalog.py --write` and
     `gen_model_meta.py --write`, regenerate Rust/PyO3/Python, compile.
   - `python-shim` / `asset` — copy the file, keep native identifiers
     if a twin exists.
   - `barrel` — update `__all__` / `mod.rs` / facade together.
   - `native` — open the mapped `.rs`, apply the hunk at the same
     function. Do not take the chance to “clean it up”.
   - `upstream-test` — drop the new test into the compat run; it
     should fail until the native hunk lands. The failing test is the
     spec.
   - `unmapped` — a new upstream file. Add a SOURCE_MAP entry
     (re-run `gen_source_map.py`), then classify it. Never leave
     unmapped files in a replay.
4. Run the isolated upstream pytest against the wheel.
5. Bump `export/UPSTREAM` to the commit just absorbed. That bump is its
   own commit.

Refuse:

- Splitting `query.rs` because it is large. Wait for upstream to split
  `query.py`.
- Renaming a private helper while replaying a behavioural fix.
- Regenerating RuntimeConstants by hand “just this once”.
- Absorbing several upstream commits into one native commit unless they
  are a single revert/fixup.

---

## 9. The order it was done in

Dependency order, not line count. Every step was finished when the upstream
tests importing only that surface passed on the wheel, and the whole of it is
done at pin `c326b1a`.

| surface | why it came where it did |
|---|---|
| repository, map, catalogs, pin | without correspondence, nothing later can be replayed |
| `constants`, `json_utils`, `contracts/types`, enums, wire helpers | everything else serialises through these |
| the remaining contracts except the constants snapshot | protocols and error types; native wrappers for the models |
| the generated constants snapshot | catalog to struct; the 524-field trap, paid once |
| leaf runtime — loop state, token counting, the chain parser, the wire format, tool retrieval, shell safety, ingress | no engine yet, and unit tests already exist |
| context, compaction, budgets, the skill index, the tool registry, dispatch, permission | the collaborators a turn reaches for |
| the engine, its snapshot, its resume, its re-arm | state ownership and the transcript |
| the turn itself, the delta bridge, finalization | the largest surface, last on purpose, against the native in-memory provider |
| the shims, the facade, the package barrel | substitution; the interpreter's own machinery is not the loop |
| the isolated upstream suite as the gate | "it substitutes" is a test result, not a claim |

The rule that shaped it: the turn was written against the NATIVE in-memory
provider only. Teaching it to call Python to get the first green test would
have made every later measurement about the wrong thing.

---

## 10. What we are not doing

- **Automatic Python→Rust transpilers** as the implementation. They do
  not preserve Protocol duck typing, Pydantic validators, or the sync
  `query()` contract, and their output cannot be replayed against a
  upstream hunk.
- **An idiomatic rewrite** that invents new module boundaries. That is
  a later project, after the two trees can move in lockstep.
- **Sharing a process with the upstream package.** The two
  distributions both own the top-level name `protocore`. A host
  installs one of them. Side-by-side import is not a goal.
- **Putting Python adapters on the inner loop as the default.** That
  keeps the GIL. Substitution of *imports* is required; substitution of
  *arbitrary Python objects into `stream_with_tools`* is the
  compatibility lane.
- **Asking a Python host to write Rust** to try the native loop. They
  construct native classes from Python (`InMemoryLLMProvider()`, later
  a native HTTP provider). Implementing a trait in a `.rs` file is only
  required of a Rust host.
- **Publishing or wiring GitLab** in this phase. The repository is
  local until the owner opens a remote.

---

## 11. Commands (once a Rust toolchain exists)

This workspace image does not currently provide `rustc` / `cargo` /
`maturin`. The files are laid out for them; they are not runnable here
until a toolchain is installed (`rust-toolchain.toml` pins 1.98.0).

```bash
# regenerate the Python facade from the pin, and the map that freezes module kinds
python3 export/scripts/gen_facade.py --write
python3 export/scripts/gen_source_map.py --write

# the gate's per-area fragments, and what is left of the previous translation
python3 export/scripts/_subsets.py --check
python3 export/scripts/check_legacy.py

# regenerate the 524-field catalog
python3 export/scripts/extract_rc_catalog.py --write
python3 export/scripts/gen_runtime_constants.py --write

# regenerate what every other model declares, and the schema of each
python3 export/scripts/gen_model_meta.py --write

# show unabsorbed upstream commits, classified
python3 export/scripts/upstream_status.py

# later
cargo test -p protocore
cargo tree -p protocore          # must not contain pyo3
maturin develop -m crates/protocore-py/Cargo.toml
```

Static portability / complexity scan of the pinned upstream tree
(radon, lizard, complexipy, plus `export/analysis/port_scan.py`):
[`export/analysis/REPORT.md`](../export/analysis/REPORT.md).
