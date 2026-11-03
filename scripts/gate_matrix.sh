#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The upstream suite on every interpreter of the matrix in
# export/gate/reference_env.toml (`matrix`; the main `python` is
# scripts/gate.sh's): the reference and the wheel, built on that interpreter,
# each in its own venvs (target/gate/venv-*-<version>) and results
# (target/upstream-gate-<version>/).
#
#   scripts/gate_matrix.sh                 # every version of the matrix
#   scripts/gate_matrix.sh 3.13.12         # one of them
#   GATE_MATRIX_TESTS="tests/unit" scripts/gate_matrix.sh   # part of the suite
#
# Logs: $GATE_LOG_DIR/matrix-<version>.log (default target/gate). Exit status:
# the worst of the versions - 0 all pass, 3 the wheel does not pass yet and
# every run says so honestly, 1 otherwise (a reference that does not
# reproduce on a version is a 1).
set -u

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}
export PYTHONDONTWRITEBYTECODE=1
unset PYTHONPYCACHEPREFIX
export GIT_NO_REPLACE_OBJECTS=1
LOG_DIR=${GATE_LOG_DIR:-target/gate}
mkdir -p "$LOG_DIR"

if [ $# -gt 0 ]; then
    versions=("$@")
else
    mapfile -t versions < <(python3 -c 'import tomllib; print("\n".join(tomllib.load(open("export/gate/reference_env.toml", "rb"))["matrix"]))')
fi
# shellcheck disable=SC2206
tests=(${GATE_MATRIX_TESTS:-})

worst=0
declare -a rows
for version in "${versions[@]}"; do
    log="$LOG_DIR/matrix-$version.log"
    env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py --python "$version" "${tests[@]}" > "$log" 2>&1
    rc=$?
    reference=$(grep -m1 '^reference   ' "$log" | sed 's/^reference *//' | cut -c1-110)
    total=$(grep -m1 '^  total ' "$log" | sed 's/^ *total *//' | cut -c1-120)
    result=$(grep '^result ' "$log" | tail -n 1 | sed 's/^result *//' | cut -c1-100)
    rows+=("$(printf '%-9s exit %s  reference: %s\n          wheel: %s\n          result: %s' "$version" "$rc" "${reference:--}" "${total:--}" "${result:--}")")
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 3 ]; then
        worst=1
    elif [ "$rc" -eq 3 ] && [ "$worst" -eq 0 ]; then
        worst=3
    fi
done

echo "== gate matrix =="
echo "head      $(git rev-parse --short HEAD)"
printf '%s\n' "${rows[@]}"
echo "logs      $LOG_DIR/matrix-<version>.log"
case "$worst" in
    0) echo "matrix    PASS" ;;
    3) echo "matrix    RED, honest" ;;
    *) echo "matrix    FAIL" ;;
esac
exit "$worst"
