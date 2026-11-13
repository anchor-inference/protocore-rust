#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# One area's gate: what scripts/gate.sh checks, cut down to the area.
#
#   scripts/unit_gate.sh <area>          # e.g. scripts/unit_gate.sh leaves
#
# Steps, each with its full output in $UNIT_GATE_LOG_DIR/<step>.log (default
# target/unit-gate/<area>):
#   stale_ext export/scripts/clean_stale_extensions.py: compiled extensions
#            an older build left in python/ (ignored by git) are removed
#            and named
#   fmt      cargo fmt --all --check
#   clippy   cargo clippy --workspace --all-targets --all-features, under scripts/gate.sh's
#            warning ceiling; clippy_release the same without features (the
#            shipped build)
#   test     cargo test --workspace; the area's own test targets (the files
#            of crates/*/tests/ its fragment of export/owners.d/ owns, golden
#            tests included) are listed with their result lines
#   owners   export/scripts/check_owners.py --diff $UNIT_GATE_BASE --area <area>
#            (default base: main) - the branch changed only the area's files
#   upstream export/scripts/run_upstream_tests.py --area <area>: the
#            reference and the wheel on the upstream test files of
#            export/gate/subsets.d/<area>.toml, the wheel's checks and the
#            binding's tests; the reference result is reused when the pin,
#            the lock, the interpreter, the plugin and the files are the same
#
# The upstream step ends with a block "== unit gate <area> ==" (see
# _unit_verdict in run_upstream_tests.py): the outcome of every node of the
# subset, the stand-ins left in the area's own modules, and every stub node
# with the stand-ins - and so the areas - it ran into.
#
# Exit status: 0 DONE - every step passes, nothing of the subset failed, is
# missing, is an error without a stand-in, and no stand-in of the area itself
# is left or reached; 3 NOT DONE - the same, except that the area still has
# stand-ins of its own (or reached ones), or source_shape / spawned_python
# passes that no exception accounts for; 1 FAIL otherwise (a dirty tree too:
# the wheel answers for a commit only).
set -u

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}
export PYTHONDONTWRITEBYTECODE=1
unset PYTHONPYCACHEPREFIX
export GIT_NO_REPLACE_OBJECTS=1

if [ $# -ne 1 ] || [ -z "$1" ]; then
    echo "usage: scripts/unit_gate.sh <area>   (areas: $(cd export/owners.d && ls *.toml | sed 's/\.toml$//' | tr '\n' ' '))" >&2
    exit 2
fi
area=$1
if [ ! -f "export/owners.d/$area.toml" ] || [ ! -f "export/gate/subsets.d/$area.toml" ]; then
    echo "unit gate refused: $area is not an area (no export/owners.d/$area.toml or export/gate/subsets.d/$area.toml)" >&2
    exit 2
fi
LOG_DIR=${UNIT_GATE_LOG_DIR:-target/unit-gate/$area}
BASE=${UNIT_GATE_BASE:-main}
mkdir -p "$LOG_DIR"
# The one ceiling the whole gate keeps.
CLIPPY_WARNING_CEILING=$(sed -n 's/^CLIPPY_WARNING_CEILING=\([0-9]*\)$/\1/p' scripts/gate.sh)

failed=0
declare -a summary
note() { summary+=("$(printf '%-16s %s' "$1" "$2")"); }
run() {
    local name=$1
    shift
    "$@" > "$LOG_DIR/$name.log" 2>&1
}

echo "unit gate $area: head $(git rev-parse --short HEAD), base $BASE, logs $LOG_DIR/, CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS"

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

# The reference result of the area's files and both wheels are made beside the
# steps that follow (see scripts/gate.sh); the upstream step finds them made.
prepare_pid=""
if [ -z "${GATE_FRESH:-}" ] && [ -z "${GATE_NO_PREPARE:-}" ]; then
    env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py --area "$area" --prepare > "$LOG_DIR/prepare.log" 2>&1 &
    prepare_pid=$!
    trap '[ -z "$prepare_pid" ] || kill "$prepare_pid" 2>/dev/null' EXIT
fi

# --- rustfmt --------------------------------------------------------------
run fmt cargo fmt --all --check
if [ $? -eq 0 ]; then
    note "fmt" "PASS"
else
    note "fmt" "FAIL ($(grep -c '^Diff in ' "$LOG_DIR/fmt.log") hunks differ)"
    failed=1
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

# --- cargo test -----------------------------------------------------------
run test cargo test --workspace
test_rc=$?
# One line per test binary: "<source> <passed> <failed>".
awk '/^ *Running / { src = $2 } /^ *Doc-tests / { src = "doc:" $2 }
     /^test result:/ { p = 0; f = 0; for (i = 1; i <= NF; i++) { if ($(i+1) ~ /^passed/) p = $i; if ($(i+1) ~ /^failed/) f = $i }
                       print src, p, f }' "$LOG_DIR/test.log" > "$LOG_DIR/test-targets.txt"
read -r test_passed test_failed < <(awk '{ p += $2; f += $3 } END { print p + 0, f + 0 }' "$LOG_DIR/test-targets.txt")
own_targets=$(python3 - "$area" <<'EOF'
import re, subprocess, sys
sys.path.insert(0, "export/scripts")
from _owners import load
owners, area = load(), sys.argv[1]
files = subprocess.run(["git", "ls-files", "crates"], capture_output=True, text=True, check=True).stdout.split()
# cargo's test targets: crates/<crate>/tests/<name>.rs and crates/<crate>/tests/<name>/main.rs
target = re.compile(r"crates/[^/]+/tests/(?:[^/]+\.rs|[^/]+/main\.rs)\Z")
print(" ".join(f for f in files if target.match(f) and owners.owner_of(f) == area))
EOF
)
own_lines=""
own_missing=0
for target in $own_targets; do
    # cargo prints the path relative to the crate: tests/<name>.rs
    rel=${target#crates/*/}
    crate=${target#crates/}; crate=${crate%%/*}
    line=$(awk -v t="$rel" '$1 == t' "$LOG_DIR/test-targets.txt" | head -1)
    if [ -z "$line" ]; then
        own_lines+=" $crate/$rel:not-run"
        own_missing=1
    else
        own_lines+=" $crate/$rel:$(echo "$line" | awk '{ print $2 "/" $3 }')"
    fi
done
own_note="the area's own targets: ${own_lines:- none}"
[ -n "$own_lines" ] && own_note+=" (passed/failed)"
if [ "$test_rc" -eq 0 ] && [ "$own_missing" -eq 0 ]; then
    note "cargo test" "PASS ($test_passed passed, $test_failed failed; $own_note)"
elif [ "$test_rc" -eq 0 ]; then
    note "cargo test" "FAIL (an own target did not run; $own_note)"
    failed=1
else
    note "cargo test" "FAIL (exit $test_rc, $test_passed passed, $test_failed failed; $own_note)"
    failed=1
fi

# --- the branch changed only the area's files -------------------------------
run owners python3 export/scripts/check_owners.py --diff "$BASE" --area "$area"
if [ $? -eq 0 ]; then
    note "owners" "PASS ($(tail -n 1 "$LOG_DIR/owners.log" | cut -c1-110))"
else
    note "owners" "FAIL ($(grep -m1 -iE 'fail|outside|not ' "$LOG_DIR/owners.log" | cut -c1-110); see $LOG_DIR/owners.log)"
    failed=1
fi

# --- the area's upstream subset on the wheel ------------------------------
if [ -n "$prepare_pid" ]; then
    wait "$prepare_pid"
    prepare_pid=""
fi
run upstream env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py --area "$area"
upstream_rc=$?
unit_block=$(sed -n "/^== unit gate $area ==\$/,\$p" "$LOG_DIR/upstream.log")
red=0
case "$upstream_rc" in
    0) note "upstream" "DONE" ;;
    3) note "upstream" "NOT DONE (honest; the block says what is left)"; red=1 ;;
    *) note "upstream" "FAIL (exit $upstream_rc, see $LOG_DIR/upstream.log)"; failed=1 ;;
esac

echo "== unit gate summary: $area =="
dirty_paths=$(git status --porcelain=v1 --untracked-files=all | wc -l)
if [ "$dirty_paths" -ne 0 ]; then
    note "tree" "FAIL ($dirty_paths uncommitted or untracked paths; the wheel answers for a commit only)"
    failed=1
fi
printf '%s\n' "${summary[@]}"
echo "logs             $LOG_DIR/"
if [ -n "$unit_block" ]; then
    echo
    echo "$unit_block"
else
    echo
    tail -n 30 "$LOG_DIR/upstream.log"
fi
echo
if [ "$failed" -ne 0 ]; then
    echo "unit gate $area  FAIL"
    exit 1
elif [ "$red" -ne 0 ]; then
    echo "unit gate $area  NOT DONE"
    exit 3
fi
echo "unit gate $area  DONE"
exit 0
