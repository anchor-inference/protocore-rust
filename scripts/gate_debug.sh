#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# A part of the upstream suite on debug wheels: debug assertions on and the
# larger frames of a debug build, which a release build does not see - a
# traversal that overflows the stack only in debug, a `debug_assert!` a race
# trips. The files: the areas of GATE_DEBUG_AREAS (default: stream, dispatch,
# integration - the turn, the tool dispatch with its cancellation, and
# tests/unit/runtime/test_deep_nesting_guard.py) and GATE_DEBUG_TESTS (default:
# tests/scenarios/test_stop.py). Verdict and exit status as a whole run of
# export/scripts/run_upstream_tests.py (GATE_WHEEL_PROFILE=debug): 0 PASS,
# 3 RED (accepted states only), 1 FAIL - a panic in the extension is an open
# failure of its node.
#
#   scripts/gate_debug.sh                  # log: $GATE_LOG_DIR/debug.log (default target/gate)
set -u

cd "$(dirname "$0")/.." || exit 1
export PYTHONDONTWRITEBYTECODE=1 GIT_NO_REPLACE_OBJECTS=1 GATE_WHEEL_PROFILE=debug
unset PYTHONPYCACHEPREFIX GATE_WHEELS_FROM
LOG_DIR=${GATE_LOG_DIR:-target/gate}
mkdir -p "$LOG_DIR"
mapfile -t files < <(python3 - "${GATE_DEBUG_AREAS:-stream dispatch integration}" <<'EOF'
import sys, tomllib
from pathlib import Path
for area in sys.argv[1].split():
    fragment = Path("export/gate/subsets.d") / f"{area}.toml"
    if not fragment.is_file():
        raise SystemExit(f"gate_debug: no area {area} in export/gate/subsets.d")
    print("\n".join(tomllib.loads(fragment.read_text(encoding="utf-8"))["files"]))
EOF
)
# shellcheck disable=SC2206 # a list of paths
files+=(${GATE_DEBUG_TESTS:-tests/scenarios/test_stop.py})
mapfile -t files < <(printf '%s\n' "${files[@]}" | sort -u)
log="$LOG_DIR/debug.log"
echo "gate debug: ${#files[@]} files of the pin on debug wheels"
env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py "${files[@]}" > "$log" 2>&1
rc=$?
echo "== gate debug =="
echo "head      $(git rev-parse --short HEAD)"
echo "files     ${#files[@]} (areas ${GATE_DEBUG_AREAS:-stream dispatch integration}; ${GATE_DEBUG_TESTS:-tests/scenarios/test_stop.py})"
sed -n '/^== upstream gate ==$/,$p' "$log" | grep -E '^(wheel |release |binding |must_run |wheel run|failed |open |FAIL |result )' | head -n 60
echo "log       $log"
case "$rc" in
    0) echo "debug     PASS" ;;
    3) echo "debug     RED, honest" ;;
    *) echo "debug     FAIL (exit $rc)"; rc=1 ;;
esac
exit "$rc"
