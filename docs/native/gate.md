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
