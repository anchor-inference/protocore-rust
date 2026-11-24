#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Local gate: compiled extensions an older build left in python/,
# formatting, clippy, the Rust tests, the runtime crate's
# dependency boundary, the checks every area declares in
# export/gate/gate.d/<area>.toml (facade, source map, ownership, gate
# fragments, legacy inventory, third-party notices, lock lint, catalogues),
# the upstream test suite at the pin on the reference package and on the
# wheel, and the owner's benchmark targets on that wheel (bench/bench_gate.py).
# Every step writes its full output to $GATE_LOG_DIR/<step>.log (default
# target/gate) and the run ends with one block of results.
#
#   scripts/gate.sh                     # everything; the reference run and the
#                                       # golden checks of an earlier gate with the same key (pin,
#                                       # lock, interpreter, plugin, files) are reused
#   GATE_FRESH=1 scripts/gate.sh        # ask the pin for all of them again
#   GATE_FMT=report scripts/gate.sh     # report rustfmt differences, do not fail
#   GATE_STEPS=lint,rust scripts/gate.sh  # only these groups of steps (default: all)
#
# Groups of steps (GATE_STEPS, comma-separated; the CI runs a group as a job
# where a runner cannot hold them all, .github/workflows/gate.yml's hosted
# `lint` job): lint (fmt, clippy with and without features), rust (cargo
# check, cargo test, the runtime crate's boundary), checks (the areas' checks
# of export/gate/gate.d), upstream (the upstream suite on the reference and on
# the wheel), bench (the owner's benchmark targets on the wheel the upstream
# step leaves). The stale-extension sweep and the tree check run with every
# selection. A run of some groups says which in its block; its PASS is a PASS
# of those groups only.
#
# Exit status: 0 when every step passes; 3 when the only things that do not
# pass are states the gate has accepted, each in a ledger of its own: upstream
# nodes that read sources (source_shape) and failures a native exception
# expects (ACCEPTED_RED of export/scripts/run_upstream_tests.py; an open
# failure, a regression, a stub node or a must-run node that does not pass is
# a FAIL), checks that wait for their module's port (listed as deferred), and
# benchmark targets whose turn is not native yet; 1 otherwise.
set -u

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
# The pinned checkout must stay the commit's tree, so nothing the gate runs
# may leave bytecode in it or read bytecode for it from a pycache prefix the
# comparison does not see; git ignores `git replace` for the pin.
export PYTHONDONTWRITEBYTECODE=1
unset PYTHONPYCACHEPREFIX
export GIT_NO_REPLACE_OBJECTS=1
LOG_DIR=${GATE_LOG_DIR:-target/gate}
mkdir -p "$LOG_DIR"

ALL_STEPS="lint,rust,checks,upstream,bench"
STEPS=${GATE_STEPS:-$ALL_STEPS}
for step in ${STEPS//,/ }; do
    case ",$ALL_STEPS," in
        *",$step,"*) ;;
        *) echo "gate refused: GATE_STEPS names $step; the groups are $ALL_STEPS"; echo "gate             FAIL"; exit 2 ;;
    esac
done
want() { case ",$STEPS," in *",$1,"*) return 0 ;; esac; return 1; }

# The gate answers for the pin and nothing else. PROTOCORE_UPSTREAM_REV points
# every export script at another commit, so a gate run with it set would
# report on that commit under the pin's name: refuse before running anything.
pin_sha=$(sed -n 's/^commit=//p' export/UPSTREAM)
if [ -n "${PROTOCORE_UPSTREAM_REV:-}" ]; then
    rev_sha=$(python3 -c 'import sys; sys.path.insert(0, "export/scripts"); import _upstream; print(_upstream.resolve_rev())' 2>/dev/null)
    if [ "$rev_sha" != "$pin_sha" ]; then
        echo "gate refused: PROTOCORE_UPSTREAM_REV=$PROTOCORE_UPSTREAM_REV is not the pin ${pin_sha:0:12}."
        echo "The gate answers for the pin only; unset it, or run"
        echo "export/scripts/run_upstream_tests.py to check another commit (not a gate)."
        echo "gate             FAIL"
        exit 2
    fi
fi

# Clippy warnings may go down, not up. Lower this when a change removes some.
CLIPPY_WARNING_CEILING=0

failed=0
red=0
declare -a summary

note() { summary+=("$(printf '%-16s %s' "$1" "$2")"); }

run() {
    local name=$1
    shift
    "$@" > "$LOG_DIR/$name.log" 2>&1
}

# --- extensions an older build left in python/ ------------------------------
# git ignores compiled extensions, so a stale one (an earlier module name)
# would otherwise sit unseen in the package and fail the facade check as
# "not generated"; it is removed here and named.
run stale_ext python3 export/scripts/clean_stale_extensions.py
stale_rc=$?
stale_line=$(tail -n 1 "$LOG_DIR/stale_ext.log")
if [ "$stale_rc" -eq 0 ]; then
    note "stale ext" "PASS ($stale_line)"
else
    note "stale ext" "FAIL ($stale_line; see $LOG_DIR/stale_ext.log)"
    failed=1
fi
grep '^removed stale extension ' "$LOG_DIR/stale_ext.log"

# --- what the upstream step waits for, made beside the steps that follow ----
# The reference run (Python, one core) and the two release wheels (fat LTO, one
# thread each for the last ten minutes) need nothing of fmt, clippy or the
# Rust tests, and those need nothing of them: they run together, and the
# upstream step finds the reference result and the wheels made (or makes what
# is missing). They are kept by key (pin, lock, interpreter, plugin; the
# wheel's input files and profile), so a run that changed only scripts or docs
# makes neither again. A run with GATE_FRESH=1 asks for everything again and
# makes it where it is needed.
prepare_pid=""
if want upstream && [ -z "${GATE_FRESH:-}" ] && [ -z "${GATE_NO_PREPARE:-}" ]; then
    env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py --prepare > "$LOG_DIR/prepare.log" 2>&1 &
    prepare_pid=$!
fi
# The areas' checks are Python on the tree and the pin; the cargo steps use target/ and the machine's cores:
# when the run has both, they go side by side and the checks' lines are read where they used to come, after
# the cargo steps' (their summary lines keep their order).
checks_pid=""
if want checks && { want lint || want rust; }; then
    python3 export/scripts/_gate_checks.py --log-dir "$LOG_DIR" > "$LOG_DIR/checks.out" &
    checks_pid=$!
fi
trap '[ -z "$prepare_pid" ] || kill "$prepare_pid" 2>/dev/null; [ -z "$checks_pid" ] || kill "$checks_pid" 2>/dev/null' EXIT

if want lint; then
# --- rustfmt --------------------------------------------------------------
run fmt cargo fmt --all --check
fmt_rc=$?
fmt_files=$(grep '^Diff in ' "$LOG_DIR/fmt.log" | sed -E 's/^Diff in (.*):[0-9]+:$/\1/' | sort -u | wc -l)
if [ "$fmt_rc" -eq 0 ]; then
    note "fmt" "PASS"
elif [ "${GATE_FMT:-strict}" = "strict" ]; then
    note "fmt" "FAIL ($fmt_files files differ)"
    failed=1
else
    note "fmt" "not enforced ($fmt_files files differ from rustfmt)"
fi

# --- clippy ---------------------------------------------------------------
run clippy cargo clippy --workspace --all-targets --all-features --message-format=short
clippy_rc=$?
clippy_errors=$(grep -E '^[^ ]+: error' "$LOG_DIR/clippy.log" | sort -u | wc -l)
clippy_warnings=$(grep -E '^[^ ]+: warning' "$LOG_DIR/clippy.log" | sort -u | wc -l)
if [ "$clippy_rc" -ne 0 ]; then
    note "clippy" "FAIL (exit $clippy_rc, $clippy_errors errors, $clippy_warnings warnings)"
    failed=1
elif [ "$clippy_warnings" -gt "$CLIPPY_WARNING_CEILING" ]; then
    note "clippy" "FAIL ($clippy_warnings warnings, ceiling $CLIPPY_WARNING_CEILING)"
    failed=1
else
    note "clippy" "PASS (0 errors, $clippy_warnings warnings, ceiling $CLIPPY_WARNING_CEILING)"
fi

# --- clippy of the release build (no features) ---------------------------
# The shipped wheel is built without the bridge's test aids; code behind
# `cfg(not(feature = ...))` compiles only here.
run clippy_release cargo clippy --workspace --all-targets --message-format=short
clippy_release_rc=$?
clippy_release_errors=$(grep -E '^[^ ]+: error' "$LOG_DIR/clippy_release.log" | sort -u | wc -l)
clippy_release_warnings=$(grep -E '^[^ ]+: warning' "$LOG_DIR/clippy_release.log" | sort -u | wc -l)
if [ "$clippy_release_rc" -ne 0 ]; then
    note "clippy release" "FAIL (exit $clippy_release_rc, $clippy_release_errors errors, $clippy_release_warnings warnings)"
    failed=1
elif [ "$clippy_release_warnings" -gt "$CLIPPY_WARNING_CEILING" ]; then
    note "clippy release" "FAIL ($clippy_release_warnings warnings, ceiling $CLIPPY_WARNING_CEILING)"
    failed=1
else
    note "clippy release" "PASS (0 errors, $clippy_release_warnings warnings, ceiling $CLIPPY_WARNING_CEILING)"
fi

fi

if want rust; then
# --- cargo check / test ---------------------------------------------------
run check cargo check --workspace --all-targets
check_rc=$?
if [ "$check_rc" -eq 0 ]; then
    note "cargo check" "PASS"
else
    note "cargo check" "FAIL (exit $check_rc)"
    failed=1
fi
run test cargo test --workspace
test_rc=$?
read -r test_passed test_failed < <(
    awk '/^test result:/ { for (i = 1; i <= NF; i++) { if ($(i+1) ~ /^passed/) p += $i; if ($(i+1) ~ /^failed/) f += $i } }
         END { print p + 0, f + 0 }' "$LOG_DIR/test.log"
)
if [ "$test_rc" -eq 0 ]; then
    note "cargo test" "PASS ($test_passed passed, $test_failed failed)"
else
    note "cargo test" "FAIL (exit $test_rc, $test_passed passed, $test_failed failed)"
    failed=1
fi

# --- the runtime crate has neither Python nor HTTP in it ------------------
run tree cargo tree -p protocore -e normal,build,dev
tree_rc=$?
bound_lines=$(grep -cE ' (pyo3|reqwest) v' "$LOG_DIR/tree.log")
if [ "$tree_rc" -ne 0 ]; then
    note "boundary" "FAIL (cargo tree exit $tree_rc)"
    failed=1
elif [ "$bound_lines" -ne 0 ]; then
    note "boundary" "FAIL (cargo tree -p protocore names pyo3 or reqwest $bound_lines times)"
    failed=1
else
    note "boundary" "PASS (no pyo3, no reqwest in cargo tree -p protocore)"
fi

fi

if want checks; then
# --- the areas' checks ------------------------------------------------------
# Every area adds the checks of its own files (the facade and the source map,
# the gate fragments and the ownership table, the legacy inventory, generated
# catalogues) in export/gate/gate.d/<area>.toml; this script is not edited
# for them. A deferred check is listed and keeps the gate RED.
if [ -n "$checks_pid" ]; then
    wait "$checks_pid"
    checks_rc=$?
    checks_pid=""
    checks_out=$(cat "$LOG_DIR/checks.out")
else
    checks_out=$(python3 export/scripts/_gate_checks.py --log-dir "$LOG_DIR")
    checks_rc=$?
fi
while IFS= read -r line; do
    [ -n "$line" ] && summary+=("$line")
done <<< "$checks_out"
case "$checks_rc" in
    0) ;;
    3) red=1 ;;
    *) failed=1 ;;
esac

fi

upstream_block=""
if want upstream; then
# --- the upstream suite at the pin ----------------------------------------
if [ -n "$prepare_pid" ]; then
    wait "$prepare_pid"
    prepare_pid=""
fi
run upstream env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py
upstream_rc=$?
upstream_block=$(sed -n '/^== upstream gate ==$/,$p' "$LOG_DIR/upstream.log")
# "failed 23 = excepted 17 + open 6": the runner's split of the failed nodes (a native
# exception's expect is in the failure, or it is not).
failed_split=$(grep -E '^failed +[0-9]+ = excepted' "$LOG_DIR/upstream.log" | tail -n 1 | sed -E 's/^failed +([0-9]+) = excepted ([0-9]+) \+ open ([0-9]+).*/failed \1 (excepted \2, open \3)/')
case "$upstream_rc" in
    0) note "upstream tests" "PASS${failed_split:+ ($failed_split)}" ;;
    3) note "upstream tests" "RED, accepted (source_shape and excepted failures only${failed_split:+; $failed_split})"; red=1 ;;
    *) note "upstream tests" "FAIL (exit $upstream_rc${failed_split:+; $failed_split}, see $LOG_DIR/upstream.log)"; failed=1 ;;
esac

fi

if want bench; then
# --- the owner's benchmark targets: a smoke on the wheel the upstream step built
# bench/bench_gate.py --quick (under a minute) runs bench/turn_bench.py on the
# wheel and judges it by the targets of bench/baseline.json: a target is judged
# on a native turn only. It runs with --report: every verdict is in the line and
# the log, a missed or not yet native target does not fail the gate and does not
# turn it RED; only a part that cannot run fails it. Drop --report when the
# targets are met, and a miss fails the gate ("not yet native" keeps it RED).
run bench python3 bench/bench_gate.py --quick --report --json "$LOG_DIR/bench.json"
bench_rc=$?
bench_line=$(grep -E '^bench +' "$LOG_DIR/bench.log" | tail -n 1 | sed -E 's/^bench +//')
case "$bench_rc" in
    0) note "bench" "${bench_line:-PASS}" ;;
    3) note "bench" "${bench_line:-RED}"; red=1 ;;
    *) note "bench" "FAIL (exit $bench_rc: ${bench_line:-see $LOG_DIR/bench.log})"; failed=1 ;;
esac

fi

echo "== gate =="
dirty_paths=$(git status --porcelain=v1 --untracked-files=all | wc -l)
if [ "$dirty_paths" -ne 0 ]; then
    note "tree" "FAIL ($dirty_paths uncommitted or untracked paths; the wheel answers for a commit only)"
    failed=1
fi
echo "head             $(git rev-parse --short HEAD)$( [ "$dirty_paths" -eq 0 ] || echo " (NOT CLEAN: $dirty_paths uncommitted or untracked paths)")"
echo "pin              $pin_sha"
[ "$STEPS" = "$ALL_STEPS" ] || echo "steps            $STEPS (GATE_STEPS; the other groups did not run)"
printf '%s\n' "${summary[@]}"
echo "logs             $LOG_DIR/"
if [ -n "$upstream_block" ]; then
    echo
    echo "$upstream_block"
fi
echo
if [ "$failed" -ne 0 ]; then
    echo "gate             FAIL"
    exit 1
elif [ "$red" -ne 0 ]; then
    echo "gate             RED (honest: nothing fails; only accepted states are short of a pass)"
    exit 3
fi
echo "gate             PASS"
exit 0
