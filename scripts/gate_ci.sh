#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# One job of .github/workflows/gate.yml: a group of scripts/gate.sh's steps, or
# one interpreter of scripts/gate_matrix.sh, or scripts/gate_debug.sh, with
# its exit status mapped the way the gate defines it and its block in the
# job's summary.
#
#   scripts/gate_ci.sh lint                # GATE_STEPS=lint scripts/gate.sh
#   scripts/gate_ci.sh upstream            # (also rust, checks, bench, or a comma list)
#   scripts/gate_ci.sh --matrix 3.13.12    # scripts/gate_matrix.sh 3.13.12
#   scripts/gate_ci.sh --debug             # scripts/gate_debug.sh (a part of the suite on debug wheels)
#
# The full output goes to target/gate-run-<name>.log and the logs of the steps
# to target/gate/ (GATE_LOG_DIR); the job prints the last lines.
#
# Exit status: 0 when the gate says PASS (0) and when it says RED (3) - the
# only things short of a pass are states the gate accepts by name (upstream
# nodes that read sources and failures a native exception expects:
# ACCEPTED_RED of export/scripts/run_upstream_tests.py; checks that wait for
# their module's port; benchmark targets whose turn is not native yet): a green
# job with a warning and the RED block in the summary. 1 for anything else (a
# FAIL - an open failure or a regression of the upstream suite is one -, a
# refusal, a crash): the job fails. Nothing is allowed to fail softly.
set -u

cd "$(dirname "$0")/.." || exit 1
mkdir -p target
if [ "${1:-}" = "--matrix" ] && [ -n "${2:-}" ]; then
    name="matrix-$2"
    block='^== gate matrix ==$'
    log="target/gate-run-$name.log"
    GATE_LOG_DIR=target/gate scripts/gate_matrix.sh "$2" > "$log" 2>&1
    rc=$?
elif [ "${1:-}" = "--debug" ] && [ $# -eq 1 ]; then
    name="debug"
    block='^== gate debug ==$'
    log="target/gate-run-$name.log"
    GATE_LOG_DIR=target/gate scripts/gate_debug.sh > "$log" 2>&1
    rc=$?
elif [ $# -eq 1 ] && [ -n "$1" ] && [ "${1#-}" = "$1" ]; then
    name=${1//,/-}
    block='^== gate ==$'
    log="target/gate-run-$name.log"
    GATE_STEPS=$1 GATE_LOG_DIR=target/gate scripts/gate.sh > "$log" 2>&1
    rc=$?
else
    echo "usage: scripts/gate_ci.sh <steps> | --matrix <version> | --debug" >&2
    exit 1
fi

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
        echo "## gate $name (exit $rc)"
        echo '```'
        sed -n "/$block/,\$p" "$log" | head -n 150
        echo '```'
    } >> "$GITHUB_STEP_SUMMARY"
fi
tail -n 80 "$log"
case "$rc" in
    0) echo "gate PASS" ;;
    3) echo "::warning::gate RED, honest ($name): only accepted states are short of a pass (see the block)" ;;
    *) echo "::error::gate FAIL ($name, exit $rc)"; exit 1 ;;
esac
exit 0
