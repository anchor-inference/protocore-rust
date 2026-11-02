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
- Areas add checks with `export/gate/gate.d/<area>.toml`; who owns which file is
  `export/OWNERS.toml` (`export/scripts/check_owners.py --diff <base> --area <area>`).

## Files

Every file this area owns is listed under `[areas.gate]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/gate.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/gate.toml`, `export/gate/log_messages.d/gate.toml`,
`export/gate/gate.d/gate.toml` (its checks) and `export/facade/native.d/gate.toml` (the
names the extension builds for its modules).
