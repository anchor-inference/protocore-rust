# Native port: area `gate`

The gate: scripts/gate.sh, the runner and its plugin, scanners, the reference environment, docs index.

Written by this area only (`export/owners.d/gate.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `scripts/gate.sh` runs the upstream suite on the pinned package and on the
  wheel and prints, per area of the port, how many nodes pass, fail, error, hit
  a stand-in or are missing. `export/scripts/run_upstream_tests.py` says what
  each outcome means.
- **What may be RED and what fails.** A whole upstream run exits 3 (RED; the
  CI job stays green with a warning and the RED block) only when the run is
  honest and every node short of a pass is of a kind `ACCEPTED_RED` of
  `run_upstream_tests.py` lists - each kept node by node in a ledger of its
  own:
  - `source_shape`: a pass that read the pin's or the facade's sources;
    `export/source_shape_exceptions.toml` names every such test (a node it does
    not name fails the run), with its native substitute where one is written;
  - `failed_excepted`: a failure whose text holds the `expect` of the node's
    native exception (`export/gate/native_exceptions.d`);
  - `facade_stand_ins`: a stand-in the facade still holds for a name not
    ported yet (listed by area as `stubs_by_area`), that no node of the run
    ran into - a node that runs into one is a `stub` node and fails the run.
    Their number is printed (`stand-ins   N in the facade, ceiling C`) and may
    not grow: more than `FACADE_STAND_IN_CEILING` of `run_upstream_tests.py`
    (0 at this writing: the facade holds no stand-in, so any one fails the
    run) fails the run; a port that removes some lowers it.

  Everything else that is not a pass is a FAIL (exit 1, a red job):
  an open failure or error, a node the reference passes that does not pass on
  the wheel (a regression - `stub` and `spawned_python` nodes are ones), a
  must-run node that does not pass, a node skipped where the reference ran it,
  and every problem of the run itself
  (`upstream_verdict`). Outside the upstream step only two more things are
  RED: a check of `gate.d` that is `deferred` (it waits for a port), and a
  benchmark target whose turn is not native yet. Tests:
  `crates/protocore-py/tests/test_gate_verdict.py` (each kind, and the real
  `gate.sh` + `gate_ci.sh` on a run with a new open failure, a regression, a
  stub node and an unmet must-run node: a red job; on accepted states only: a
  green job with the RED block).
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
- Why a node failed decides what it is. The plugin keeps the text of every
  failure (`failure_text` in the summary: the message of each exception of the
  chain and the `E` lines of the traceback, where pytest's assert rewriting
  puts the values), and the runner judges each `failed` / `error` node by it
  (`_judge_failures`):
  - **`stub`**: the node touched a stand-in (`touched_stub`) *and* its failure
    names one (`UnbuiltError`, or a message holding `... is not built yet`):
    the stand-in raised and the test stopped on it, in its own assert, a
    `wait_for` or a task that died. Its first reason in `stub_reasons` says
    `failed after touching a stand-in` (or `error`) and the node is in
    `failed_touching_stub` of `comparison.json`. Touching a stand-in is not
    enough: a node that touched one and failed on something else is open.
  - **`excepted`**: the node has a native exception (`native_exceptions.d`) and
    the exception's `expect` text is in the failure. The node stays `failed`;
    the exception says what the wheel cannot do (the test patches or reads a
    Python internal the native turn does not have) and names the crate or
    binding test that holds the property instead. `failed_excepted`.
  - **`open`**: any other failure, with the reason it was not excused
    (`failure_reasons`): no exception and no stand-in in the failure, or an
    exception whose `expect` is not in the failure (the node fails for another
    reason than the one the exception was written for, or no longer fails the
    way it did). `failed_open`. This is a defect of the wheel or of the test.
  The run prints `failed      N = excepted X + open Y` (and `scripts/gate.sh`
  copies it into its own "upstream tests" line: `RED, accepted (...; failed 7
  (excepted 7, open 0))`) and lists the open nodes
  with their reasons; every `failed=` / `error=` count in a row is written
  `failed=23(excepted=17 open=6)`. The command, its exit codes and the block
  are otherwise unchanged. The unit gate fails an area for every `open` node.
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
| `clippy` | `cargo clippy --workspace --all-targets --all-features` (the bridge's test aids are features) | an error, or more warnings than the ceiling of `scripts/gate.sh` (0) |
| `clippy release` | `cargo clippy --workspace --all-targets`: the build the shipped wheel is, where `cfg(not(feature = ...))` code compiles | the same |
| `cargo test` | `cargo test --workspace`; the area's own test targets (the `crates/*/tests/<x>.rs` and `<x>/main.rs` its fragment owns, golden tests included) are listed with passed/failed | a failure, or an own target that did not run |
| `owners` | `check_owners.py --diff $UNIT_GATE_BASE --area <area>` (base `main`) | the branch changed a file of another area |
| `upstream` | `run_upstream_tests.py --area <area>`: the reference and the wheel on the files of `export/gate/subsets.d/<area>.toml`, the wheel's checks, the binding's tests (all of them); and the release wheel (below) | see below |
| `tree` | `git status` | anything uncommitted or untracked: the wheel answers for a commit |

The suite and the binding's tests run on a wheel built with feature `gate`
(the bridge's test aids). The wheel a release ships is built as well, without
any feature, in `target/gate/venv-release`: every facade module imports from it
and its extension is the file it carries, none of `_TestTurn`, `_TestState`,
`PROTOCORE_RT_WAKEUP`, `py_enter_on_workers` is in its extension or importable,
`runtime_info()` has the five release counters, the binding's tests pass (the
bridge's own `test_rt_*` need the test aids and are left out), and so do the
139 must-run nodes. A problem there is a FAIL of the run (`release` line of the
block).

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
  is `missing`/`extra`, `failed`/`error` that no native exception excuses
  (`open`: its failure holds neither the exception's `expect` nor a stand-in), skipped
  where the reference ran it, or a must-run node (the 139 of
  `test_token_counting_parity.py`) did not pass (`stub` included).
- **NOT DONE** (exit 3): nothing fails, but the area's own modules still hold
  stand-ins (`_rs.unbuilt_names()` by `SOURCE_MAP.toml` area), a `stub` node
  ran into one of them, a `source_shape`/`spawned_python` pass is not
  accounted for (a source-shape exception names it; `spawned_python` never is),
  a `stub` node of an area that declares `waits_on` (`subsets.d/<area>.toml`)
  waits for another area (a stand-in the run cannot name counts as
  undeclared; without the key this is not checked), or the subset has nodes and none of them passed: then nothing
  of the area is verified on the wheel, whichever areas' stand-ins hold the
  nodes. `SOURCE_MAP.toml` gives each module to the area that builds its
  Python surface - `runtime/query` and `runtime/query_engine` to
  engine-surface - so the stand-ins of the engine count as engine-surface's
  own.
- **DONE** (exit 0): none of that. `stub` nodes may remain (each waiting for an
  area of `waits_on`, where the area declares it); each is listed with the stand-ins, and so the areas,
  that hold it: that list is what the area reports as waiting for others. An area with an empty subset (above) is judged
  by its Rust and binding tests alone.

"Blocked by" is as exact as the run can be: an `UnbuiltError` names its
stand-in in full (the node's own, or the one that stopped its file from
collecting); a reach names the name the test code loaded and is matched with
every stand-in of that last name; a node that only moved the counter of
stand-in uses is `(not named)`.

The reference result is cached per set of files (`target/upstream-gate/
reference-cache.json`, `reference-cache-<hash>.json` for an area) and reused,
without a flag, when its key is the same: the pin, the lock, the interpreter,
`export/UPSTREAM`, `export/gate/reference_env.toml`, the plugin, the node ceilings and the test
paths. A result is kept only when it reproduces what the pin's suite gives.
`--fresh-reference` or `GATE_FRESH=1` runs the reference again. Each worktree
has its own `target/` (`PROTOCORE_GATE_CACHE` moves the cache's lock files and
wheels elsewhere, so worktrees can share them); `PROTOCORE_PINNED_DIR` is
shared or not as `_upstream.py` says.

## How the gate keeps its time

A whole gate used to take half an hour or more, most of it the same work done
again. What it keeps and what it runs together, none of it changing a verdict:

- **Kept by key.** The reference result (above); the golden checks of
  `_gate_golden.py` (key: golden file, generator, every script of
  `export/scripts/` and case of `export/gate/golden_cases/`, arguments, lock,
  reference environment, pinned tree); both wheels (`_gate_build.py`).
  `GATE_FRESH=1` asks for everything again.
- **Wheels.** The gate's wheel (feature `gate`: the suite, the binding's tests
  and the benchmark run on it) and the release wheel (no feature) are built
  once per key and kept in `target/gate/cache/wheels/<kind>/<key>/` (the newest
  two of each kind). The key is the git object ids of every file of the tree
  except the top-level `docs`, `export`, `scripts`, `bench`, `.github`, the
  Markdown of the front and `clippy.toml`, and the `tests`, `benches` and
  `examples` of each crate, plus the profile: cargo features, interpreter,
  `rustc -vV`, `maturin --version`, the compiler's environment (`RUSTFLAGS`,
  `RUSTC*`, every `CARGO_*` but the ones that only say where things are kept,
  `MATURIN_*`, `PYO3_*`, `PROTOCORE_*`). A new top-level entry counts as an
  input until `NOT_INPUTS` says otherwise. A tree with any uncommitted or
  untracked path has no key: its wheel is built, used and not kept. Each build has a cargo target directory of its own
  (`target/gate/cargo-gate`, `cargo-release`), so the two go together and
  `cargo clippy` and `cargo test` do not wait for them.
- **Beside the Rust steps.** `scripts/gate.sh` and `scripts/unit_gate.sh` start
  `run_upstream_tests.py --prepare` after the stale-extension step: the
  reference run and both wheels are made while fmt, clippy, the Rust tests and
  the checks run (`$LOG_DIR/prepare.log`), and the upstream step waits for it
  and finds them made. `GATE_NO_PREPARE=1` does without.
- **Checks.** The checks of `gate.d/` (the generators' `--check`, the goldens,
  the provider parity) run `GATE_CHECK_JOBS` at a time (default 4, 1 = one
  after the other); their lines come out in the order of the fragments.
- **Shards.** The wheel run, and each of the identity reruns, is cut across
  `shards` pytest processes (`export/gate/shards.toml`, `GATE_SHARDS=1` for
  one process), each in a venv of its own (`target/gate/venv-wheel-shard<k>`,
  the child hook's pointer and reports belong to a venv). A test file is not
  cut; files go longest first onto the lightest shard by the durations the
  plugin recorded (`durations-wheel.json`, else the reference's). The files
  that assert a wall-clock budget (`quiet`) run alone afterwards, in one
  process, so this gate's own processes are not what loads the machine under
  them. `_gate_shards.merge` joins the summaries; the verdict, the block and
  `comparison.json` have the form a single process gives. The benchmark is not
  sharded: it runs alone on the finished wheel, as before.
- **Every node once.** The block's `shards` line gives the number of shards, the
  test files and how many reference nodes ran, ran in more than one shard or in
  none; a file in no shard or two, or a node that ran twice or not at all, FAILs
  the run (`shard_report` in `comparison.json`).
- **Binding tests.** The binding's own tests (`crates/protocore-py/tests`), on
  the gate's wheel and on the release wheel, run on `GATE_BINDING_JOBS` pytest-xdist
  workers (default 4, in the gate's lock; 1 = one process). The two runs go
  together; the files of `binding_quiet` in `shards.toml` (`test_rt_gil.py`
  measures a thread's time on a CPU) run afterwards, alone, one wheel after the
  other, and the counts of the parts are added in the one summary line.
  Outside the gate the same environment is `scripts/gate_binding_env.sh <wheel>`
  (the lock, mypy among it, and the wheel installed over it); `mypy --strict` runs
  in `test_facade_surface.py`, and `test_gate_binding_env.py` fails when the
  environment lacks the locked mypy. A node of the pin that starts a child
  interpreter (the native-estimator switch of `test_token_counting_parity.py`)
  imports the pin's package when it runs from the pinned checkout in the usual
  way and fails; `export/scripts/gate_pin_run.py --venv <venv> <test paths>` runs
  it with the gate's child hook and `PYTHONSAFEPATH=1`, as the gate does.
- **The wheel as the distribution `protocore`.** The wheel check refuses a wheel
  without `Provides-Dist: protocore`, without the record
  `protocore-<version>.dist-info` (`export/scripts/gate_dist_stub.py`, made from
  `pyproject.toml` into `dist-data/`), with a `RECORD` that is not exact, or whose
  `importlib.metadata.version("protocore")` differs from `protocore.__version__`.

## A node that does not end: the per-node timeout

`run_upstream_tests.py` gives the plugin `node_timeout` (`NODE_TIMEOUT_SECONDS`,
300 s): a node whose setup, call and teardown run longer is interrupted,
again every `NODE_TIMEOUT_REPEAT_SECONDS` while it still runs. Inside an
event loop every task of the loop is cancelled: an exception raised into
whatever the loop is stepping lands in a host coroutine a native turn
awaits, which the turn reads as that call's failure and goes on (measured:
the turn of `test_a_failed_wind_down_does_not_leave_its_notice_behind` on a
wheel without the run ceilings ran on through it), while a cancel of its
consumer ends it. Outside a loop a `GateNodeTimeout` is raised in the main
thread (a `BaseException`, so `except Exception` does not swallow it). The node is `failed`, named in
the summary's `timed_out` and in the runner's log (`timed out   wheel: ...`),
and the session goes on. A node still running `NODE_TIMEOUT_GRACE_SECONDS`
after its timeout is stuck outside Python: `faulthandler` ends the process
with every thread's stack in `<summary>.stacks`, and the runner stops with
that path instead of "without a summary". Before this a turn that never
ended (a native turn without its run ceilings, which looped on a model that
always calls a tool) held the whole gate for good, with no output.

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
  or when a node moved `drives_total` more than `drives_native`. The two move
  in different places: `drives_total` for every drive the bridge launches and
  every Python turn of the facade (`protocore._rs.note_python_drive()`),
  `drives_native` only when the native engine's turn body starts a turn, so
  the bridge's test turn and a Python turn each fail the check
  (`test_rt_runtime_info.py::test_the_gate_fails_a_turn_node_whose_turn_was_not_native`). The block's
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

- An entry excepts its nodes only while its `native_substitute` runs clean
  (`check_source_shape.answered`): on the wheel they are still
  `source_shape`, and `unit_gate.sh` accepts them. A substitute is
  `check_source_shape.py::<fn>` (run by `--check`) or
  `crates/<crate>/tests/<file>.rs::<fn>` (must exist; `cargo test` runs it).
  A substitute asserts the test's own property on the wheel or this tree,
  not a neighbouring one (declaration parity is not "every field has a
  reader").
- A substitute's property may wait for a port (`wait`: the module it
  inspects is not translated yet): `--check` exits 3 and the nodes are not
  excepted. An entry without a substitute is open: also exit 3.
- When all a substitute waits for is other areas' ports (`wait(...,
  on_others=True)`: the readers of a constant live in the turn's modules),
  `unit_gate.sh` lists its nodes like `stub` nodes, `blocked by:
  (source-shape substitute waits)`, and does not hold the owning area for
  them. The whole gate stays RED until the substitute is clean.
- A whole run of the gate fails when the file and the reference's reads
  differ (a node reads sources and is not named, or a named function reads
  nothing): rescan with `--write`.

At the pin: 32 nodes, 27 functions in 10 files (rc 12, integration 8,
types 2, gate 2, engine-surface 1, dispatch 1, tools 1). Substitutes:

| Test file | Substitute | Asserts | Now |
|---|---|---|---|
| `test_core_import_boundary.py` | `check_import_boundary` | the facade's tracked modules (≥ 60) import no `protocore_*`; the runtime crate depends on no other workspace crate | clean |
| `test_constant_readers.py` | `check_rc_readers` | every field of the crate's `LoopConstants` is read in `crates/protocore/src` outside its declaration (through the constants object or as a string key), except the pin's ledger `tests/host_owned_constants.txt`, which the crate must not read; the pin's floors (150 fields, 100 read) | waits on other areas: on the rc branch 19 of 264 fields have a reader |
| `test_documented_constants.py` | `check_documented_constants` | the pin's own scan of its pages (`_claims`, `NOT_A_CONSTANT`) against the crate's fields; the pin's floors | waits for `LoopConstants` in main; clean on the rc branch |

The other seven files wait for their areas.

The HTML-entity tables of the a3 translation are gone with their
generator: the pin has no terminal-answer normalizer
(`terminal_payload_normalize` is not a module of a26).

## Python 3.12, 3.13 and 3.15: `scripts/gate_matrix.sh`

`run_upstream_tests.py --python <version>` runs the reference and the wheel
on another interpreter of `reference_env.toml` (`python` or `matrix`), in
`target/gate/venv-{reference,wheel}-<version>` with results in
`target/upstream-gate-<version>/`. `scripts/gate_matrix.sh [version…]` runs
every `matrix` version and prints one block; exit 0 / 3 / 1 as the runner.
At the pin `0e80b0c` (2.0.0b1) the reference reproduces 4 952 / 4 813 / 139 / 0 / 0
on 3.14.3 and the wheel gives 4 916 passed, 29 `source_shape`, 7 excepted, 0 stub,
0 open. The matrix (3.12.13, 3.13.12) was last run at the previous pin `5e0f073`,
where reference and wheel gave the same counts on all three versions; it has not
been run again at `0e80b0c`.

CPython 3.15.2 (python-build-standalone, installed by uv 0.13.9, the first of
the pinned line that lists it; 0.10.12 knew `3.15.0a7` only) joined the matrix
at the 2.0.0b2 pin `d17adf3`: the reference reproduces 4 981 passed, 139 skipped
(5 120 nodes) and the wheel gives 5 082 passed, 29 `source_shape`, 9 excepted,
0 stub, 0 open, with the binding's tests passing (4 818 on the gate's wheel,
4 248 on the release wheel). The environment on 3.15 is not the 3.14 one: the
lock holds, under a `python_full_version >= '3.15'` marker, pydantic 2.14.4 with
pydantic-core 2.50.5 (the first core with a cp315 wheel is 2.48.0, and pydantic
2.13 asks for 2.46.x), markupsafe 3.0.4 and PyYAML 6.0.4 (the locked versions
have no 3.15 wheel); every other interpreter installs what it did. What 3.15
changed for the port: Unicode 17.0 (`text_analysis/tables.rs`), its own shell
deny table (`safety/patterns.rs`), a `\uXXXX` escape at the end of a JSON
document read on as an unterminated string (`json_utils-py315.jsonl`), a
frozen `slots=True` dataclass refusing an unknown name with `FrozenInstanceError`
instead of a `TypeError`, and Pydantic 2.14's own moves (`get_type_ref`,
the `exclude_computed_fields` of a field serializer's info).

## Benchmarks: `bench/`

`bench/turn_bench.py` runs the same scenarios on the reference (`R`) and on
the wheel (`N`, `C`), each with that implementation's interpreter:

```sh
taskset -c 2-5 target/gate/venv-reference/bin/python bench/turn_bench.py --impl reference --json R.json
taskset -c 2-5 target/gate/venv-wheel/bin/python bench/turn_bench.py --impl wheel --lane native --json N.json
```

Scenarios: turn latency at 0/1k/3k messages (text, one tool call), 10 000
deltas through `async for`, 8 parallel Python async tools (50 ms sleep and
no-op), during the 3k turn a 1 ms ticker's lag and the longest time one
callback held the loop (the time the kernel kept the loop's thread off the CPU
left out, from `/proc/thread-self/schedstat`), the first and a repeated
`snapshot()` at 3k and its JSON size, the memory after the 3k history and after
20 runs (`rearm()` between them) in a fresh interpreter: anonymous (`RssAnon`
of `/proc/self/status`, judged), file (`RssFile`) and total resident set
(both reported only; see "The memory target" below). A scenario that reaches
a stand-in prints `unavailable` with the name. Every row records the turns
it ran (its warm-up included) and how far the runtime's `drives_native` and
`drives_total` moved meanwhile; a row that runs no turn (the snapshot) records
whether the call it measures is the extension's.

`bench/components.py` measures the parts of a turn one by one on either
implementation: `build_llm_request` with `estimate_request_prompt_tokens`
and the warm `estimate_history_tokens_uncalibrated` at 0/1k/3k/8k, the stale
result trim (switched on) at the same sizes, `migrate_snapshot` of a 3k
engine snapshot at versions 11, 10 and 1, `model_dump`/`model_validate` of
3k messages, and the render of every recorded bundled-template case of the
prompt goldens.

`bench/baseline.json` holds the owner's four approved targets (turn <= 5 ms
at every history size; no callback holds the loop > 2 ms during a turn at
3k; a repeated snapshot at 3k <= 5 ms; anonymous memory after 20 runs within
+-10% of anonymous memory after the history) and the reference's numbers at the pin with the
configuration they were taken in; `bench/record_baseline.py` records it
again (pinned to cores 2-5). The targets are absolute (milliseconds, a share
of the process's own memory) and the collector's rows are judged against the
pin measured in the same run on the same interpreter, so neither depends on
the interpreter the gate runs; the reference's numbers in the file were
taken on 3.12.13 and are shown beside the wheel's, not judged against.

`bench/bench_gate.py` judges the wheel: the four targets from the turn
scenarios, each `pass`, `miss` or `not yet native`, and the components, the wheel's median against the pin's,
a part slower than the pin named (no approved target; the verdict does not
change). A target is judged only when each scenario it reads is native on
its own (`scenario_native`): both drive counters moved by exactly the row's
turns, or, for a row without a turn, the extension's call ran and nothing was
driven. A scenario that reached a stand-in, or ran one turn on the Python
loop, keeps its targets `not yet native`, whatever the other scenarios of
the run did - a fast Python loop does not count. Exit 0 PASS, 3 RED (a target not native yet), 1 FAIL (a native target
missed, or a part could not run). `--report` compares and prints but does not
change the exit status: a miss or a target not yet native ends in
`bench  REPORT (turn miss (...); loop not yet native (...); ...)` and exit 0;
only a part that cannot run still fails. `scripts/gate.sh` runs it with
`--quick --report` (fewer repeats, no 8k history; under a minute) as its
`bench` check after the upstream step, on the venvs that step left, and puts
the REPORT line into its own: the smoke runs `bench/turn_bench.py --impl wheel`
on every gate, shows how far the wheel is from the owner's targets and fails
nothing until they are reached. When they are, drop `--report` in
`scripts/gate.sh` and a missed target fails the gate. The metric of the bench
is `w4-bridge`'s to polish; the gate only judges what it prints.

### The memory target

The target judges the **anonymous** resident memory (`RssAnon` of
`/proc/self/status`: heap, stacks, what the process allocated), after the 3k
history and after 20 runs, in a fresh interpreter, within +-10 %. The bench also
prints the file part (`RssFile`: the pages of `_rs.so` and the other mapped
files) and the total resident set on a `memory info` line and in the report;
they judge nothing. Until 2026-11-13 the target judged the total.

Why it changed. The total moves with the layout of the code in the library, not
with what a turn allocates: a probe module of about 170 KB that nothing calls,
linked into the extension, raised the growth from 8.74 % to 9.40 % (the margin to
the 10 % line went from 1.3 to 0.6 points), every byte of it file pages. The
anonymous figure was the same to the KiB:

| 5 runs (median) | total growth | anonymous growth | anonymous after history -> after 20 runs |
|---|---|---|---|
| wheel before the probe | +8.74 % | +5.22 % | 46.828 -> 49.273 MiB |
| the same with 170 KB of unused code | +9.40 % | +5.23 % | 46.824 -> 49.277 MiB |
| `7b0c172` | +8.52 % | +5.23 % | 46.922 -> 49.375 MiB |

A target that moves when unused code is added judges the linker. The metric is
defined, with these numbers, in `bench/baseline.json` (`config.memory_metric`;
`bench/record_baseline.py` keeps it when it records again, and records the
reference's anonymous and file figures beside the total). A kernel without
`RssAnon` (not Linux, or before 4.5) is a loud refusal: `memory_fields` raises
`MemoryUnavailable`, the memory rows print `unavailable: MemoryUnavailable: ...`
and the target is never `pass` (not a zero that passes). Tests:
`crates/protocore-py/tests/test_gate_bench.py`.

## CI: `.github/workflows/`

The repository lives on GitHub, private. Its standard hosted runner (2 vCPU,
8 GB, 14 GB of disk; `bench.json` of a CI run records `cpus 2`) cannot hold
the gate: the gate's and the release's fat-LTO wheels built together hold
11.2 GB of anonymous memory (two `rustc` of the extension at about 4.5 GB
each), and the runner was killed ("The runner has received a shutdown
signal", exit 143). So the heavy jobs run on one self-hosted runner (labels
`self-hosted, linux, x64, protocore-rust`; a systemd user unit with
`MemoryMax=24G`, `CPUQuota=800%`, `Nice=10`, idle I/O, `NoNewPrivileges`, one
job at a time), and what is light stays hosted, so it is seen when the
self-hosted runner is down:

| job | runner | what it runs |
|---|---|---|
| `lint` | hosted | `GATE_STEPS=lint` (fmt, clippy with `--all-features` and without; one cargo job: 3.5 GB anonymous instead of 6.9 GB with two) and `cargo deny --locked check` (`deny.toml`: licenses, RustSec advisories, yanked and unmaintained crates, sources) |
| `stack-depth` | self-hosted | `cargo test -p protocore --test ports_stack_depth` (debug: a document 100 000 deep on a 256 KiB thread, what the ingresses admit on a 2 MiB worker stack, the scan for unguarded recursion). `json_values_nested_past_the_stack_are_walked_whole` asserts that its walks hold less than 1 GiB at once (about 0.15 GB of heap and 0.34 GB of RSS in a debug build; the binary peaks at about 0.5 GB). It held 10 GB before the JSON diff stopped copying its path per level |
| `miri` | hosted | `cargo miri test -p protocore --lib` on the pinned nightly (`GATE_NIGHTLY`), the subset of `docs/native/integration.md` (json_utils, locks, stack switching, snapshot, stemmers, ask_user, history, types, evidence, run state, clock; the four tests that do not end under the interpreter skipped by name) |
| `fuzz` | hosted | every target of `fuzz/` (`cargo fuzz list`) for 60 s, `-rss_limit_mb=4096 -timeout=30`, cargo-fuzz 0.13.2 on the pinned nightly; a crash, leak, OOM or timeout fails the job, the input is kept as an artifact |
| `pr-review`, `approve` | hosted | pull requests only: see "who runs what where" |
| `wheels` | self-hosted | `wheels.yml`: the manylinux_2_28 wheels, the sdist, the gate's wheel, their manifest, the smoke |
| `gate` | self-hosted | the groups of `scripts/gate.sh` the `lint` job does not run (`rust`, `checks`, `upstream`, `bench`) on `python` (3.14.3, the version the owner's hosts run), on the wheels of `wheels`. `lint` is not run twice: the hosted job runs the same script on the same toolchain, on every push and every pull request of the repository, and the one self-hosted runner has a queue |
| `matrix` (3.12.13, 3.13.12, 3.15.2) | self-hosted | `scripts/gate_matrix.sh <version>` (the binding's tests and the pin's suite), on the same wheels |
| `debug` | self-hosted | `scripts/gate_debug.sh`: the areas `stream`, `dispatch` (with `test_deep_nesting_guard.py` and the cancellation tests) and `integration` and `tests/scenarios/test_stop.py` of the pin on debug wheels (`GATE_WHEEL_PROFILE=debug`: both wheels without `--release`, debug assertions on). A `debug_assert!` that a race trips (a panic) is an open failure of its node: the job is red until it is fixed, never hidden |

Every gate job runs `scripts/gate_ci.sh <groups>` (or `--matrix <version>`,
`--debug`): the gate's output in `target/gate-run-<name>.log`, its block in
the job's summary, and the exit status mapped as the gate defines it - 0 PASS;
3 RED: a green job with a warning and the RED block, and 3 now means only the
accepted states (`ACCEPTED_RED` upstream, a deferred check, a benchmark target
not native yet; see "What may be RED and what fails" above); anything else
fails the job - a new open failure or a regression of the upstream suite is a
FAIL. Nothing is `continue-on-error`.

`GATE_STEPS` (see the head of `scripts/gate.sh`) runs some groups of the
gate's steps; a run of some groups says which in its block.

### CI: who runs what where (the trust model)

The self-hosted runner is a developer's machine, so the line is drawn by what
runs where:

- **What runs on the machine itself** is the runner, the pinned actions
  (checkout, artifacts) and the workflow's own steps, which only start
  containers: `scripts/gate_container.sh`, `scripts/gate_manylinux.sh` and
  `scripts/gate_wheel_smoke.sh` (they read `scripts/gate_pins.sh`). The runner
  needs docker, which is root on the machine; so these files and
  `.github/**` are trusted code, and a pull request that changes them is read
  before it is approved (below).
- **Everything the repository's code does** - cargo, `build.rs`, proc
  macros, maturin, the tests, the gate's Python, the binding, the pin's suite
  on the wheel - runs in a container (`scripts/gate_container.sh`): an image
  by digest (`GATE_IMAGE_GATE`, Debian 12 with git, gcc and python3 in
  `/usr/bin`, for the gate, matrix, debug and stack-depth jobs and the aarch64
  smoke; the manylinux_2_28 image for the x86_64 build, the sdist and the
  x86_64 smoke; the cross image for the aarch64 build); the checkout,
  the upstream checkout, the job's inputs read-only and its outputs; a `HOME`
  of its own, empty, made for the command and removed after it; run as the
  user, `--cap-drop=ALL`, `no-new-privileges`, a pid limit, memory and CPU
  limits of its own (`GATE_DOCKER_ARGS`). **No docker socket and no `HOME` of
  the machine** inside. That is why the jobs do not use `container:`: the
  runner mounts `/var/run/docker.sock` into a job container. The aarch64 smoke
  runs QEMU user mode inside such a container too (only the image's root
  filesystem is unpacked on the machine, from the image by digest).
  `check_workflow.py` refuses a self-hosted step that starts cargo, rustup,
  Python, uv, maturin, pytest or a gate script outside `gate_container.sh`,
  and any `container:`/`services:` on a self-hosted job.
- **Caches by trust class.** `GATE_CI_CLASS` is `pr` for a pull request and
  `trusted` for a push to main and a tag; each class has its own directory
  under `GATE_CI_CACHE_ROOT/<class>` (the runner's unit sets the root): cargo
  and rustup homes, uv's cache and interpreters, checked downloads, and a
  `target/` per job slot (cargo's builds, the gate's venvs and reference
  cache), the reference results and golden stamps that outlive it, and the
  wheels one run hands from job to job. A trusted build never reads what a pull request could have written.
  The checkout itself is fresh for every job (no `clean: false`). The
  job-completed hook removes containers a cancelled job left and keeps the
  runner's directory under 60 GB (the `pr` cache goes first).
- **The model in force.** The repository is private on a plan without
  required reviewers for private repositories, so `self-hosted-pr` cannot
  have any: `approve` fails closed on every pull request, and **a pull
  request gets the hosted jobs only** (`lint`, `miri`, `fuzz`). The
  self-hosted jobs (`wheels`, `gate`, `matrix`, `debug`, `stack-depth`) run
  on a push to main and on a tag (`release.yml`), which are trusted - the
  work lands on main directly, so the cost is that a pull request's gate is
  seen after its merge. Self-hosted jobs for pull requests can be switched on
  when the repository is on GitHub Enterprise or public: create the
  environment `self-hosted-pr` with required reviewers as below, and
  `approve` lets an approved pull request through; nothing in the workflows
  changes.
- **Pull requests.** No job runs for a pull request from a fork. For a pull
  request of the repository, the hosted `pr-review` job lists in its summary
  the files of the pull request that run on the machine (`.github/**` and the
  scripts above), and every self-hosted job waits for `approve`, a job of the
  environment `self-hosted-pr`: a reviewer of that environment approves the
  run on its page after reading them. `approve` fails closed: when the
  environment has no required reviewers (GitHub makes a missing environment
  without any rule) it fails, and no self-hosted job runs.
  The environment is configured in the repository's settings (Settings →
  Environments → New environment `self-hosted-pr` → Required reviewers, with
  "Prevent self-review"; no deployment branch rule is needed). GitHub offers
  required reviewers on a private repository only on GitHub Enterprise (on
  Free, Pro and Team for public repositories only).
- **What this does not cover.** An approved pull request that changes the
  host-side files above runs them on the machine as the runner's user: the
  review is the boundary for those. The pull requests' cache is shared by all
  pull requests (an approved one could leave something for the next one, never
  for main). The hosted jobs are fresh machines; the hosted `lint` job's cargo
  cache is saved from main only.

### CI: how the run keeps its time

A push to main runs eighteen checks, all of them on every push (lint, miri, fuzz,
stack depth, debug wheels, the three builds of the wheel build, eight smoke legs,
gate 3.14, matrix 3.12, 3.13 and 3.15). The one self-hosted runner takes one job at a
time, so the time of a run is the sum of the self-hosted jobs, and what is kept
or done together is what shortens it, none of it a check dropped or moved to a
schedule:

- **The three fat-LTO builds run side by side** (`wheels.yml`, step "Wheels"):
  x86_64 release, x86_64 gate and aarch64 release, each a container of its own
  (`--memory=10g --cpus=4`) with its own cargo target directory. Each is waited
  for; one that fails fails the step. The bench still measures the gate's wheel,
  built with the release profile (fat LTO, one codegen unit) like the one that
  ships.
- **The wheels do not go through the artifact store between jobs of one run on
  the machine.** The wheels job keeps `wheels-x86_64` and `wheels-aarch64` under
  `<cache>/handoff/<run id>/` (`gate_container.sh --handoff put`); the smoke,
  matrix and gate jobs copy them from there (`--handoff get`) and download the
  artifact only when they are not there (another machine, a cleaned cache). Both
  ways end in the manifest check of `run_upstream_tests.py` / `gate_wheel_smoke.sh`.
- **The reference result and the golden stamps outlive `target/`.** The
  job-completed hook empties the slots' `target/` directories when the runner's
  directory passes its cap; the reference result of the pin's suite (key: pin,
  `export/UPSTREAM`, lock, interpreter, `reference_env.toml`, plugin, ceilings,
  test paths, container image) and the passed golden checks are also kept under
  `/cache/gate-reference` (`GATE_REFERENCE_CACHE`), which that cleaning leaves
  alone. A key that changed makes the result again; `GATE_FRESH=1` too.
- **`lint` runs once**, in the hosted job.
- **The areas' checks run beside the cargo steps** (`scripts/gate.sh`: Python on the
  tree and the pin, started with the reference result and read where they always
  were, after `lint` and `rust`; their summary lines keep their order). A run of
  `checks` alone starts them where it did before.
- **Every concurrent job has a slot of its own** (`matrix-<version>`,
  `smoke-<cpXYZ>`, the builds above), and the tools are installed under a lock,
  so a second runner can take jobs of the same run. A second runner shares
  `GATE_CI_CACHE_ROOT` with the first (the wheels one job hands over are found
  there; without it the jobs download the artifact as before), and its
  job-completed hook must remove only the containers of its own runner: every
  container carries `protocore-rust-ci` and `protocore-rust-ci-runner=<RUNNER_NAME>`.
  The self-hosted jobs ask for the cores and the memory of the machine in
  `GATE_DOCKER_ARGS`; two runners together must fit the host.

### CI: pins and the manifest

- **Pins** (`scripts/gate_pins.sh`, one `KEY=value` per line): the four
  images by digest; uv (`reference_env.toml`'s version), rustup-init, PyYAML
  (by `--require-hashes`) and qemu-aarch64-static by sha256; a dated nightly;
  maturin and auditwheel by version and, with their dependencies, by the sha256
  of every file the index lists (`export/gate/build_tools.lock`, installed with
  `uv pip sync --require-hashes --no-build`; `check_workflow.py` holds the pinned
  versions equal to the lock and refuses an install that bypasses it).
  `scripts/gate_tools.sh` fetches each once
  into the class's download cache, checks the sha256 before every use, and
  refuses a mismatch; a rustup in `CARGO_HOME` (and every proxy beside it)
  must be the pinned rustup-init byte for byte or it is installed again, and
  self-update is off. Every container prints the image it ran and the tools
  their versions (`container ...`, `tool ...` lines), and every build writes
  `build-info.json` (image, glibc, rustc, cargo, rustup, maturin, auditwheel,
  uv, features). To move a pin: the new digest
  (`docker buildx imagetools inspect <image>:<tag>`) or the release's
  `.sha256`, one line.
- **Manifest** (`export/scripts/gate_manifest.py`): the wheels job writes,
  per architecture, `manifest.json` (the commit; per file its kind,
  architecture, features, size, sha256 and the build-info of its build) and
  `SHA256SUMS`. Every consumer verifies both before it uses a file: both
  present and naming the same digests, every file those bytes, no wheel or
  sdist the manifest does not list, the commit the tree's. `GATE_WHEELS_FROM`
  (`_given_wheels` of `run_upstream_tests.py`) refuses anything else, never
  falling back to a build; the smoke verifies in the container that installs
  the wheel; the release verifies each build and writes one manifest and
  `SHA256SUMS` of its own. The manifest is the producer's statement, kept with
  the artifacts of the same run: it catches a file changed or swapped on the
  way, not a dishonest producer (that would need an attestation of a trusted
  builder).

### CI: wheels and release

**Wheels** (`wheels.yml`, called by `gate.yml` and by `release.yml`, on the
self-hosted runner). `scripts/gate_manylinux.sh [--arch x86_64|aarch64]
[--features gate] [--sdist]`: maturin in the manylinux_2_28 container (glibc
2.28), abi3 for CPython 3.12 and later, fat LTO - x86_64 in
`quay.io/pypa/manylinux_2_28_x86_64`, aarch64 cross-compiled in
`ghcr.io/rust-cross/manylinux_2_28-cross` (the image maturin-action uses),
both by digest, through `gate_container.sh` (a slot per build, `wheels-<arch>-<release|gate|sdist>`: its own cargo target directory and its own container files). `auditwheel
show` must call each wheel `manylinux_2_28_<arch>`. The containers run under
dockerd, outside the runner's limits, so the job gives them limits of their own (`GATE_DOCKER_ARGS`: `--memory=10g --cpus=4` for each of the three builds, which run side by side - each is one single-threaded fat-LTO link of about 4.5 GB, so the three take what the slowest takes, 11 minutes of 30 - the rest of the job's containers `--memory=16g --cpus=6`; the gate's jobs 20 GB and 8 CPUs). The sdist
must carry the manifests, the lock, `rust-toolchain.toml`, the licences and
the Python package. With `gate-wheel` the job also builds the gate's wheel
(feature `gate`). `scripts/gate_wheel_smoke.sh <arch> <cp312|cp313|cp314|cp315>
<build dir>` verifies the build's manifest, installs its release wheel with its
dependencies only and runs `export/scripts/gate_wheel_smoke.py` on the
manylinux_2_28 image's CPython: `protocore` and `protocore._rs` come from
where the wheel was installed, the extension is its one abi3 object, and a
text turn on `InMemoryLLMProvider` streams its deltas and is one native drive.
x86_64 runs in a fresh venv in a container that sees only the build
directory; aarch64 runs under QEMU user mode without touching the host's
binfmt_misc, in a container that sees the image's root filesystem read-only:
uv installs the wheel and its aarch64 dependencies into a fresh directory, and
`qemu-aarch64-static -L <rootfs>` (multiarch/qemu-user-static v7.2.0-1, by
sha256) runs the image's python on it.

The `gate` and `matrix` jobs do not build wheels: `GATE_WHEELS_FROM=<dir>`
(`/w/in/wheels`, the artifact handed to the container read-only) makes
`run_upstream_tests.py` take `<dir>/gate/*.whl` and `<dir>/release/*.whl`
instead of building them, after the manifest check above, and only when the
features are the gate's and the tree is its commit; any other case is a
refusal. So the suite, the binding's tests, the release checks and the
benchmark run on the very wheel a release ships, on every interpreter.

**Windows and macOS** (`platforms.yml`, called by `release.yml` and started by
hand; a push or a pull request does not run it). There is no container to build
them in, so each platform has a hosted runner of its own - `win_amd64` on
`windows-2025` (MSVC), `macosx_11_0_arm64` on `macos-15`, `macosx_10_12_x86_64` on
`macos-15-intel` - a fresh machine per job. `scripts/gate_platform.sh tools` takes
uv from its release archive by the sha256 of `gate_pins.sh`
(`GATE_UV_SHA256_WIN_AMD64`, `_MACOS_ARM64`, `_MACOS_X86_64`), the interpreters of
`reference_env.toml` by uv, maturin from `build_tools.lock` by hash, and
`rust-toolchain.toml`'s toolchain by the runner's rustup. `build` makes the release
wheel as the manylinux ones are made (`--release --locked`, fat LTO, abi3,
`gate_dist_stub.py finish` and `verify`), checks its name against the platform tag
(`MACOSX_DEPLOYMENT_TARGET` 11.0 and 10.12) and, on macOS, that the extension links
only the system's libraries; `build ... gate` makes the gate's wheel without LTO (it
only feeds the tests). The manifest is written as for the manylinux builds and the
artifact is `platform-<tag>`. `smoke` runs on every interpreter of
`reference_env.toml`: `gate_wheel_smoke.py` with the wheel's dependencies only (the
extension is `_rs.abi3.so`, or `_rs.pyd` on Windows), then
`export/scripts/gate_platform_smoke.py` with its extras - every module imports,
`unbuilt_names()` is empty, a tool turn on a Python provider and one on the native
provider against a loopback server, and `_run_started_monotonic` on
`time.monotonic()`'s base. `binding` runs `crates/protocore-py/tests` on the gate
wheel with `requirements.lock`, against the upstream core checked out at the pin. On
Windows it adds `tzdata` (`GATE_TZDATA_WINDOWS`, by hash: the probes read zones,
and Windows has no zone database) and runs in UTF-8 mode (the tests read the
repository's files without naming an encoding); the tests of the gate's own
scripts, which lock with `fcntl` and start shell scripts, are left out there
(`conftest.py`), and a few cases skip where the platform cannot state them (a
proxy variable told apart from its lowercase name, a nesting depth past
pydantic-core's lower limit on Windows, `/proc`).

**Release** (`release.yml`): a tag `v<version>` (it must be
`pyproject.toml`'s version) runs `wheels.yml` and `platforms.yml`, the recipes,
and keeps `release-<tag>`: the five release wheels and the sdist under
`<dir>/<kind>/` with their build-info, one `manifest.json` and `SHA256SUMS`, as the
run's artifact. Then the `publish` job, the only job of any workflow with
`contents: write`, verifies that artifact again, puts the six files side by side
with a `SHA256SUMS` over exactly their names and `manifest.json`, and runs
`gh release create <tag> --verify-tag` (a pre-release for a, b, rc and dev
versions). A tag whose Release exists fails there instead of replacing a file a
host has locked by its sum. Nothing goes to a package index.

`export/scripts/check_workflow.py` (a `gate.d/gate.toml` check, `workflow`)
reads the five files (the workflows and `.github/actions/setup`, which only
the hosted jobs use) and checks: triggers and `contents: read` (only
`approve` adds `actions: read`, to read its environment's rules, and only the
release's `publish` has `contents: write`); no
`continue-on-error` on a job or a step, `fail-fast: false`, a timeout on every
job; every outside action pinned to a commit; each job's `if:` (the fork
guard, the pull-request jobs, the approval for every self-hosted job);
`approve` in `self-hosted-pr`, failing closed; `GATE_CI_CLASS`; the
self-hosted jobs run the repository's code in containers only (above), with
limits, on a fresh checkout; every group of `ALL_STEPS` runs in one job and none twice (`lint` in
the hosted job, the others in `gate`) through `gate_ci.sh`, which maps 0 / 3 / anything else, and the upstream verdict is
`upstream_verdict`; `matrix` is `reference_env.toml`'s `matrix`; both take the
wheels job's wheels through `GATE_WHEELS_FROM`, verified against the manifest;
the builds run side by side with each one waited for, each with a slot of its
own; the smoke, matrix and gate jobs take the wheels from the machine first and
download the artifact otherwise; the gate job's interpreters and `cargo fetch`; `cargo deny`; the hardening
jobs' commands; the debug job; the pins (digests, sha256s, uv's version, a
dated nightly) and no unpinned download or image by tag; the upstream checkout
beside the repository with its history; the scripts and files the steps name
exist; x86_64 + aarch64 + the gate's wheel through `gate_manylinux.sh`, the
sdist, the manifest written and verified by the smoke and the release, the
smoke on two architectures and four interpreters; the three hosted platforms,
each built, smoke-tested on every interpreter and run through the binding's tests,
with uv pinned per platform; the release taking, verifying and counting every
platform's wheel; and that nothing publishes but `publish`, which creates the
Release once, after `collect`, from the verified artifact. On the CI (`CI` set) a missing PyYAML is a failure, not a skip.
`crates/protocore-py/tests/test_gate_workflow.py` runs it against the real
files and the ways of drifting (including a step that runs cargo or a gate
script on the machine, a `container:` job, a self-hosted job that does not
wait for the approval, an approval that does not fail closed, an image by tag,
a pin that moved), and runs `gate_ci.sh` on a gate that exits 0, 3, 1 and 2;
`crates/protocore-py/tests/test_gate_ci_split.py` holds `GATE_STEPS`,
`GATE_WHEELS_FROM` and the manifest (a replaced byte, other checksums, a stray
wheel, another commit: refused); `crates/protocore-py/tests/test_gate_verdict.py`
the verdict.

## Patches the tests make: `scan_monkeypatch.py`

`export/scripts/scan_monkeypatch.py --write` walks every test file of the pin
for `monkeypatch.setattr`/`delattr`, `mock.patch`/`patch.object`,
`setattr(...)` and assignments to attributes of imported `protocore` names,
resolves each target through the file's imports and writes
`export/gate/monkeypatch.toml`: per site its class, why, the scope (test,
fixture, helper) and the node ids it reaches (after parametrization, from
`pytest --collect-only` in the reference venv; the venv is built if missing).

- `port` (a): an attribute of an object the test holds (`engine.*`,
  `run.tools.*`) or the clock (`time.time`, `time.monotonic`, `<module>.time`)
  in a test that only drives a turn: the turn reaches it through Python; and a
  name of a translated module the binding looks up through Python when it
  builds (`HONOURED` in the script: the registry's `AnalyzedCatalogue` and
  `ToolIndex`, `Lexicon.from_translations`, the surface's `estimate_tokens`),
  believed only while both hold: the binding's source still carries the lookup
  that reads the name at the moment of the build, and a binding test that
  replaces the name and counts the replacement's calls is still defined.
  `check_honoured.py` (a gate check) takes each of the two away from a copy and
  requires the target to be `native` again; a `native` target of the table that
  the scan no longer honours is a `FAIL` (its nodes are failing, not waiting
  for a port);
- `host`: the test holds the object but the binding does not see the patch,
  so it is not counted as honoured: a method of `engine.context_manager` that
  the native manager does not have, the seams `engine.needs_compaction` /
  `needs_emergency_compaction` (the native turn does not read them), and the
  clock in a test that calls `resume_from_snapshot` (the native resume reads
  the engine's own `Clock`). `UNWATCHED_ENGINE_ATTRS` and the methods of the
  pin's `ContextManager` are the rule; a name leaves it when the binding
  watches the patch. Every such node needs that or an entry in the owning
  area's `native_exceptions.d/<area>.toml`;
- `refused`: a method replaced on an engine's `context_manager` (by `setattr`
  or assignment) that the native `ContextManager` has. The binding refuses the
  replacement with `UnbuiltError` (`__setattr__` of a manager an engine holds,
  and an engine handed a manager that already carries one), so the patching
  node stops loudly in its setup: it is `stub`, never a silent pass, and no
  exception is needed. The scan believes it only while
  `crates/protocore-py/src/bind/context_manager/manager.rs` holds the refusal
  (the `engine_held` flag, `__setattr__`, `UnbuiltError`) and the method is in
  its `#[pymethods]` block; otherwise the site is `host` again. A node with a
  refused site is not a `host` node whatever else it patches (it stops at the
  refusal); its seam sites stay in the file as `host` sites. Nodes counted:
  `refused_nodes` in `monkeypatch.toml`.
- `native` (b): a function, class, method or module reference of a `native`
  or `hybrid` module: the native turn does not see the patch, and every node
  needs an entry in the owning area's `native_exceptions.d/<area>.toml`;
- `other` (c): the standard library, the tests' own code, `shim` modules.

At the pin: 56 sites (port 9, host 12, refused 9, native 22, other 4); 23
class (b) nodes and 7 `host` nodes of 4 915 (together 30; ceiling 1 % = 49). The gate's
`monkeypatch` check (`--check`) fails (exit 1) on a stale file and on a class
(b) node without an exception whose target the extension already builds (a
name of `export/facade/native.d`); it is RED (exit 3) while a class (b)
target is still a stand-in ("pending a port") and while a `host` node has
no exception ("the binding does not see the patch"). `_gate_checks.py`
treats exit 3 of any check as RED.

## Native exceptions: `native_exceptions.d/<area>.toml`

A test of the pin the wheel answers with a native substitute, because it
patches or reads a Python internal the native turn does not have. One entry
per group of node ids:

```toml
[[exceptions]]
tests = ["tests/unit/runtime/test_x.py::test_name[param]"]
reason = "what the test patches and why the native turn does not see it"
native_substitute = "crates/protocore/tests/x.rs::the_same_property"
expect = "assert (0, 0) == (1, 1)"
```

`expect` is required (`_subsets.py --check` refuses an entry without it): the
text of the assertion or error the node fails with on the wheel, which the run
looks for in the failure text. A node that fails with other text is `open`,
so the exception cannot hide a real defect behind the node's name. It is a
substring, written from what the failure prints: for a node that fails today
it was taken from the failure on the wheel; for a node that passes or is a
`stub` today (13 of the 30) it is what the assertion prints when the patch is
not seen (found by running the node with module patches ignored) or, for the
two that wait for `compaction_state`, the stand-in's own message - those two
entries are to be rewritten when the stand-in lands. Nothing excuses a node
that passes: an exception on a node that **passes** is `stale` - it hides the
regression of the day the node fails for another reason - and the run fails on
it (`stale` lines and `exceptions ... stale=N` in the block, `stale_exceptions`
in `comparison.json`; a unit gate FAILs too). Remove the entry. Two kinds are
not stale and are listed: an exception on a node that is a `stub` waits for the
port that makes the node run (`exceptions_on_stub`); and one on a node
`scan_monkeypatch.py` requires an exception for (class `native` or `host` in
`monkeypatch.toml`: the node patches what the native turn calls directly, and may
pass all the same) is that check's ledger (`exceptions_kept_by_scan`) - taking it
away FAILs the `monkeypatch` check, so it goes when the scan stops requiring it.


An entry may carry `outcome = "either"` (the only value) and `silent_difference = N`
(the number of the entry of `docs/native.md`; `_subsets.py --check` refuses the
one without the other, and any other value of `outcome`). It is for a node whose
result the loop's timing decides and not the code, so that no run of it can say
that the exception is no longer needed: `test_a_cut_made_after_the_server_reported_its_usage_charges_that_usage`
(silent difference 15) fails on a release wheel in all but a few runs and passes
on a debug one. The rule: a pass is **not stale** - the node is counted in
`kept (outcome either)=N` of the `exceptions` line, listed by its id with its
silent difference, and put in `exceptions_kept_either` of `comparison.json`; a
failure is judged as any other (`_judge_failures`): the `expect` text must be in
it, otherwise the node is `open`. Nothing else changes: an exception without the
key on a node that passes is still `stale`, and nothing is run twice.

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
  area's package, `SOURCE_MAP.toml`) are the integration area's; the
  generator's stamp `export/facade/FROZEN` is the facade area's, with the
  generator.


## Files

Every file this area owns matches a pattern of `export/owners.d/gate.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/gate.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/gate.toml`, `export/gate/log_messages.d/gate.toml`,
`export/gate/gate.d/gate.toml` (its checks) and `export/facade/native.d/gate.toml` (the
names the extension builds for its modules).

## Golden files against the pin

Every file of `export/gate/golden/` is what the pinned package answered, and the
Rust golden tests replay it on the crate; written from anything else, they would
check the crate against itself. So the gate asks the pin again: each generator
of `export/gate/golden_cases/` takes `--check` (a check of its area's
`gate.d/<area>.toml`), runs on the pinned checkout in an interpreter with the
gate's lock (`export/scripts/_gate_golden.py`), and the file must come out byte
for byte: `contracts_core`, `contracts_stores`, `budgets`, `runtime_constants`,
`json_utils` (and its 3.12 / 3.13 / 3.15 cases on the matrix interpreters of
`reference_env.toml`), `prompts` (recorded again from the pin's whole suite,
about two minutes). A check whose golden file, generator and the scripts it may import,
arguments, lock, reference environment and pin are those of a check that passed
is not run again (`GATE_FRESH=1` asks again).
