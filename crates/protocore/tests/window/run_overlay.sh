#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The pin's own suite with the window's names served by the native extension.
#
# Copies the pinned checkout (export/pinned/<sha>) to OUT, puts the extension
# of WHEEL beside its package as protocore/_rs.abi3.so, and runs the pin's
# tests in the reference venv with the plugin window_overlay.py, which swaps
# every name of export/facade/native.d/window.toml into the pin's modules
# (and every module that imported one) before the tests import them. The
# pin's own Pydantic models then flow through the native functions: this is
# how the window's subset is checked while those models are still stand-ins
# in the wheel.
#
#   crates/protocore/tests/window/run_overlay.sh WHEEL OUT [pytest args...]
set -euo pipefail
wheel=$(realpath "$1"); out=$2; shift 2
root=$(git rev-parse --show-toplevel)
commit=$(sed -n 's/^commit=//p' "$root/export/UPSTREAM")
pinned=${PROTOCORE_PINNED_DIR:-$root/export/pinned}/$commit
python=${REFERENCE_PYTHON:-$root/target/gate/venv-reference/bin/python}
rm -rf "$out"; mkdir -p "$out/tree"
(cd "$pinned" && git ls-files -z | xargs -0 cp --parents -t "$out/tree")
(cd "$out/tree" && git init -q && git add -A && git -c user.name=overlay -c user.email=overlay@localhost commit -qm pin)
"$python" - "$wheel" "$out/tree/protocore/_rs.abi3.so" <<'EOF'
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
(name,) = [n for n in z.namelist() if n.endswith(".so")]
open(sys.argv[2], "wb").write(z.read(name))
EOF
cp "$root/crates/protocore/tests/window/window_overlay.py" "$out/"
cd "$out/tree"
WINDOW_FRAGMENT="$root/export/facade/native.d/window.toml" PYTHONPATH="$out/tree:$out" \
    "$python" -m pytest -q -p no:cacheprovider -p window_overlay "$@"
