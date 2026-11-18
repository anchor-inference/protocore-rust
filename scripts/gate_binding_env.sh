#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The environment the binding's tests (crates/protocore-py/tests) run in on a
# developer's machine: the same packages, at the same versions and sha256, as
# the gate's (export/gate/requirements.lock - pytest, pytest-asyncio, xdist,
# httpx, pydantic, PyYAML and mypy, which `test_mypy_strict_...` and the
# facade checks of test_facade_surface.py run on the wheel), on the gate's
# interpreter, with a wheel installed over them.
#
#   scripts/gate_binding_env.sh <wheel> [<venv>]     # default venv: target/binding-env
#
# The environment is made again every time (`uv pip sync`: a package that is
# not in the lock is removed). It ends by importing mypy and the wheel and
# printing the versions; without mypy it fails, so a run of the tests that
# cannot reach `mypy --strict` is not mistaken for a green one.
set -euo pipefail

cd "$(dirname "$0")/.."
[ $# -ge 1 ] && [ -f "$1" ] || { echo "usage: scripts/gate_binding_env.sh <wheel> [<venv>]" >&2; exit 2; }
wheel=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
venv=${2:-target/binding-env}
python=$(sed -n 's/^python = "\(.*\)"$/\1/p' export/gate/reference_env.toml)
mypy_locked=$(sed -n 's/^mypy==\([^ ]*\) .*/\1/p' export/gate/requirements.lock)
[ -n "$mypy_locked" ] || { echo "gate_binding_env: export/gate/requirements.lock locks no mypy" >&2; exit 1; }

uv venv -q --allow-existing --python "$python" "$venv"
uv pip sync -q --python "$venv/bin/python" --require-hashes --no-build export/gate/requirements.lock
uv pip install -q --python "$venv/bin/python" --no-deps --reinstall "$wheel"
"$venv/bin/python" -P - "$mypy_locked" <<'PY'
import sys
import mypy.version
import protocore
import pytest
if mypy.version.__version__ != sys.argv[1]:
    raise SystemExit(f"gate_binding_env: mypy {mypy.version.__version__}, the lock has {sys.argv[1]}")
print(f"binding env: python {sys.version.split()[0]}, pytest {pytest.__version__}, mypy {mypy.version.__version__},"
      f" protocore {protocore.__file__}")
PY
echo "run: PYTHONDONTWRITEBYTECODE=1 PROTOCORE_PINNED_TREE=<the pinned checkout> $venv/bin/python -P -m pytest -q -p no:cacheprovider --no-cov crates/protocore-py/tests"
