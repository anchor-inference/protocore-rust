# Native port: area `gate`

The gate: scripts/gate.sh, the runner and its plugin, scanners, the reference environment, docs index.

Written by this area only (`export/owners.d/gate.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `scripts/gate.sh` runs the upstream suite on the pinned package and on the
  wheel and prints, per area of the port, how many nodes pass, fail, error, hit
  a stand-in or are missing; until the port lands it reports RED, which says
  the run itself is honest. `export/scripts/run_upstream_tests.py` says what
  each outcome means.
- What a pass must not have done to count as `passed` (`stub_reasons` in
  `target/upstream-gate/comparison.json`): use a stand-in (hits less the
  import base), reach one (`sys.monitoring`, `_gate_child.Reach`), receive one
  as a parameter or fixture value, use a wider fixture that did, live in a
  module whose own code used one at import, start a Python that did, or
  tamper with the gate's `sys.monitoring` tool (the tracing is armed again;
  the reason starts with `tampered`). A pass that started a process that may
  be a Python (a Python, a shell - `shell=True`, `os.system`, `os.popen` -
  `os.posix_spawn`, `os.spawn*`, `os.fork`) that no report accounts for is
  `spawned_python`; reports name their node and parent pids and are matched
  by them, not by count. The wheel venv gets `_gate_child.py` and a `.pth`
  for that (also: `protocore` imports from the wheel only, in every
  interpreter there).
- Identity rerun: after the wheel run every pass runs again with every
  stand-in bound to `None` and with every stand-in deleted (an import
  statement still binds `None`); a pass that does not pass then, and passes
  on a control run without the swap, is `stub` ("depends on a stand-in by
  identity": `hasattr`, `getattr(m, "x", None)`, `sys.modules[...]`, default
  arguments, class attributes, values computed at import). The block's
  `identity` line gives the count and the time it took.
- The pinned checkout is used under `flock` (`_upstream.pinned_tree`).
- Areas add checks with `export/gate/gate.d/<area>.toml`.

## One area's gate: `scripts/unit_gate.sh <area>`

What an area runs while it works and before it hands its branch over:

```sh
export CARGO_BUILD_JOBS=4                     # the default; the machine is shared
UNIT_GATE_LOG_DIR=<dir> scripts/unit_gate.sh leaves; echo "EXIT=$?"
```

Do not pipe it into `tail`: read the exit status and the block. Steps (logs in
`$UNIT_GATE_LOG_DIR`, default `target/unit-gate/<area>/`):

| Step | What | Fails when |
|---|---|---|
| `fmt` | `cargo fmt --all --check` | any difference |
| `clippy` | `cargo clippy --workspace --all-targets` | an error, or more warnings than the ceiling of `scripts/gate.sh` |
| `cargo test` | `cargo test --workspace`; the area's own test targets (the `crates/*/tests/<x>.rs` and `<x>/main.rs` its fragment owns, golden tests included) are listed with passed/failed | a failure, or an own target that did not run |
| `owners` | `check_owners.py --diff $UNIT_GATE_BASE --area <area>` (base `main`) | the branch changed a file of another area |
| `upstream` | `run_upstream_tests.py --area <area> --reuse-reference`: the reference and the wheel on the files of `export/gate/subsets.d/<area>.toml`, the wheel's checks, the binding's tests (all of them) | see below |
| `tree` | `git status` | anything uncommitted or untracked: the wheel answers for a commit |

An area without upstream test files (ports, contracts-core, contracts-stores,
bridge, facade, compat, native-provider) still builds and checks the wheel and
runs the binding's tests; its answer is its Rust and binding tests.

The upstream step ends with `== unit gate <area> ==`:

```text
subset      N test files, M reference nodes (reference: passed=… skipped=…)
outcomes    passed= source_shape= spawned_python= failed= error= stub= skipped= missing= extra=
own stubs   K stand-ins in modules of <area> (SOURCE_MAP area): names…
blocked by  contracts-core=12 rc=3 (not named)=2   (stub nodes per area whose stand-in they ran into)
stub        <node>  [stub]  blocked by: contracts-core:protocore.contracts.types.Message, …
FAIL        <every reason the subset fails>
details     target/upstream-gate/unit-<area>.json
unit        DONE | NOT DONE (honest: …) | FAIL (…)
```

- **FAIL** (exit 1): the run is not honest (any reason the whole gate has:
  the wheel's checks, the binding's tests, a collection error without
  `UnbuiltError`, the checkout changed, a dirty tree), or a node of the subset
  is `missing`/`extra`, `failed`/`error` without touching a stand-in, skipped
  where the reference ran it, or a must-run node (the 139 of
  `test_token_counting_parity.py`) is neither `passed` nor `stub`.
- **NOT DONE** (exit 3): nothing fails, but the area's own modules still hold
  stand-ins (`_rs.unbuilt_names()` by `SOURCE_MAP.toml` area), a `stub` node
  ran into one of them, or a `source_shape`/`spawned_python` pass is not
  accounted for (a source-shape exception names it; `spawned_python` never is).
- **DONE** (exit 0): none of that. `stub` nodes may remain; each is listed with
  the stand-ins, and so the areas, that hold it: that list is what the area
  reports as waiting for others.

"Blocked by" is as exact as the run can be: an `UnbuiltError` names its
stand-in in full (the node's own, or the one that stopped its file from
collecting); a reach names the name the test code loaded and is matched with
every stand-in of that last name; a node that only moved the counter of
stand-in uses is `(not named)`.

The reference result is cached per set of files (`target/upstream-gate/
reference-cache-<hash>.json`) and reused when the pin, the lock, the
interpreter, the plugin and the files are the same. Each worktree has its own
`target/`; `PROTOCORE_PINNED_DIR` is shared or not as `_upstream.py` says.

## The native path and the engine's class

- The reference run notes per node which turn functions ran
  (`sys.monitoring` tool 5, `PY_START`, disabled at once for any other code
  object): `QueryEngine.run`, `QueryEngine.answer_pending`, `query._query`,
  `_query_raw`, `_drive_turn`, `resume`, `resume_interrupts`, `answer_pending`,
  `resume_approved_tool` (and `QueryEngine.resume_from_snapshot`, which is
  noted but does not by itself make a turn node). At the pin, on the
  engine-surface subset: 39 of 132 nodes are turn nodes.
- The wheel run reads `protocore._rs.runtime_info()` (a dict of monotonic
  process counters: `drives_native`, `drives_total`, `inline_host_calls`,
  `branch_host_tasks`, `sync_direct_calls`, `py_enter_on_workers`) before
  and after every node, when the extension has it, and keeps what moved.
- FAIL when a turn node passes on the wheel without `drives_native` moving,
  or when a node moved `drives_total` more than `drives_native`. The block's
  `native_path` line gives the counts, `runtime_info=yes|absent` and whether
  `QueryEngine` is built; `target/upstream-gate/gate-trace.jsonl` has, per
  node, the reference's turn functions, the wheel's counters and the outcome.
- `runtime_info()` itself is the bridge area's (`crates/protocore-py/src/rt/`):
  the drive, the trampoline and `py_enter` are what count. Until it is
  there, no turn node may pass - with the engine a stand-in, none does.
- The wheel's `QueryEngine`, once it is not a stand-in, must have
  `protocore._rs.QueryEngineCore` in its MRO: checked by the wheel probe
  before the run (a wheel check) and by the plugin at the end of the session
  when a test imported the module.

## Tests that read source: `check_source_shape.py`

Which nodes read the package's text is measured on the reference: the gate
plugin runs the same audit hook there (`open` of the pin's files outside
`tests/`, `git` run) and keeps `reference_source_reads` in the reference
summary. `export/scripts/check_source_shape.py --write` writes
`export/source_shape_exceptions.toml` from the last whole reference run: one
entry per test file with its functions, what they read and the owning area;
`reason` and `native_substitute` are written by hand and survive a rescan.

- An entry with a `native_substitute` excepts its nodes: on the wheel they are
  still `source_shape`, and `unit_gate.sh` accepts them. A substitute is
  `check_source_shape.py::<fn>` (run by `--check`) or
  `crates/<crate>/tests/<file>.rs::<fn>` (must exist; `cargo test` runs it).
- An entry without one is pending: `--check` exits 3 (RED) and lists it.
- A whole run of the gate fails when the file and the reference's reads
  differ (a node reads sources and is not named, or a named function reads
  nothing): rescan with `--write`.

At the pin: 32 nodes, 27 functions in 10 files (rc 12, integration 8,
types 2, gate 2, engine-surface 1, dispatch 1, tools 1). Answered:
`tests/test_core_import_boundary.py` by `check_import_boundary` (the
facade's tracked modules - at least 60 - import no `protocore_*` package;
the runtime crate depends on no other workspace crate). The other nine files
wait for their areas.

The HTML-entity tables of the a3 translation are gone with their
generator: the pin has no terminal-answer normalizer
(`terminal_payload_normalize` is not a module of a26).

## Patches the tests make: `scan_monkeypatch.py`

`export/scripts/scan_monkeypatch.py --write` walks every test file of the pin
for `monkeypatch.setattr`/`delattr`, `mock.patch`/`patch.object`,
`setattr(...)` and assignments to attributes of imported `protocore` names,
resolves each target through the file's imports and writes
`export/gate/monkeypatch.toml`: per site its class, why, the scope (test,
fixture, helper) and the node ids it reaches (after parametrization, from
`pytest --collect-only` in the reference venv; the venv is built if missing).

- `port` (a): an attribute of an object the test holds (`engine.*`,
  `engine.context_manager.*`, `run.tools.*`) or the clock (`time.time`,
  `time.monotonic`, `<module>.time`): the turn reaches it through Python;
- `native` (b): a function, class, method or module reference of a `native`
  or `hybrid` module: the native turn does not see the patch, and every node
  needs an entry in the owning area's `native_exceptions.d/<area>.toml`;
- `other` (c): the standard library, the tests' own code, `shim` modules.

At the pin: 48 sites (port 22, native 22, other 4), 23 class (b) nodes of
4 915 (ceiling 1 % = 49). The gate's `monkeypatch` check
(`--check`) fails on a stale file and on a class (b) node without an
exception whose target the extension already builds (a name of
`export/facade/native.d`); while the target is still a stand-in it is RED
(exit 3, "pending a port"). `_gate_checks.py` treats exit 3 of any check as
RED.

## Who owns which file

`export/owners.d/<area>.toml`, one fragment per area: `files` (paths and globs:
`*`/`?` within a segment, `**` any number of segments) and `examples` (where
the area's next files go). `export/scripts/check_owners.py` (the gate's
`owners` step) fails when a tracked file has no owner or two, when patterns of
two areas can match one path at all - a future file too, checked on the
patterns themselves - when a fragment is not owned by its own area, and when
an example is not its area's. `check_owners.py --diff <base> --area <area>`
fails when a branch changed a file outside its area. An area adds a new file
by adding a pattern to its own fragment.

Conventions the fragments follow:

- an area's fragments are its own: `export/owners.d/<a>.toml`,
  `export/facade/native.d/<a>.toml` and the facade modules generated from it,
  `export/gate/{subsets,native_exceptions,log_messages,gate}.d/<a>.toml`,
  `docs/native/<a>.md`;
- new tests: `crates/protocore/tests/<a>_*.rs` or `<a>/**` (a test crate
  `<a>/main.rs`), `crates/protocore-py/tests/test_<a>_*.py`, with `<a>` the
  area's name in snake case - `ctx` for `context`, whose name is a prefix of
  `context_manager`;
- a module directory belongs to the area of its module file
  (`contracts/<m>.rs` and `contracts/<m>/**`, `bind/<a>.rs` and `bind/<a>/**`);
- a Rust module of `crates/protocore/src` is its source map area's
  (`export/SOURCE_MAP.toml`), plus `ports/**` and `exec/**` (ports) and the
  files of `runtime/query/` and `runtime/query_engine/` split by area;
- a facade module `python/protocore/<m>.py` is generated from the pin and the
  names of the one fragment that may name it, the fragment of the area that
  owns the file; the Python objects of the contracts are the types area's,
  the shims and data copied from the pin the facade area's;
- shared files (workspace manifests, `lib.rs`, `mod.rs` files that are no
  area's package, `SOURCE_MAP.toml`, `FROZEN`) are the integration area's.

`export/scripts/gen_facade.py` still names the old table in two messages; it
is frozen (`export/facade/FROZEN`) and changes with the facade area's next
change of the generator.

## Files

Every file this area owns matches a pattern of `export/owners.d/gate.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/gate.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/gate.toml`, `export/gate/log_messages.d/gate.toml`,
`export/gate/gate.d/gate.toml` (its checks) and `export/facade/native.d/gate.toml` (the
names the extension builds for its modules).
