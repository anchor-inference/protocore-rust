# Native port: area `gate`

The gate: scripts/gate.sh, the runner and its plugin, scanners, the reference environment, docs index.

Written by this area only (`export/OWNERS.toml`); the shared index is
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
  module whose own code used one at import, or start a Python that did; a pass
  that started a Python with no report back is `spawned_python`. The wheel
  venv gets `_gate_child.py` and a `.pth` for that (also: `protocore` imports
  from the wheel only, in every interpreter there).
- The pinned checkout is used under `flock` (`_upstream.pinned_tree`).
- Areas add checks with `export/gate/gate.d/<area>.toml`; who owns which file is
  `export/OWNERS.toml` (`export/scripts/check_owners.py --diff <base> --area <area>`).

## Files

Every file this area owns is listed under `[areas.gate]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/gate.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/gate.toml`, `export/gate/log_messages.d/gate.toml`,
`export/gate/gate.d/gate.toml` (its checks) and `export/facade/native.d/gate.toml` (the
names the extension builds for its modules).
