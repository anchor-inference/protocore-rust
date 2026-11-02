#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Local gate: formatting, clippy, the Rust tests, the runtime crate's
# dependency boundary, the upstream test suite at the pinned commit, every
# generated file against its generator (THIRD_PARTY_LICENSES included) and
# the wheel's surface against the upstream declarations.
# Every step writes its full output to $GATE_LOG_DIR/<step>.log (default
# target/gate) and the run ends with one block of results; the exit code is
# non-zero when any enforced step failed.
#
#   scripts/gate.sh                  # everything, building the wheel
#   GATE_SKIP_BUILD=1 scripts/gate.sh  # reuse the installed extension, if it
#                                      # was built from this tree as it is now
#   GATE_FMT=strict scripts/gate.sh  # fail on any rustfmt difference
#
# Formatting is reported, not enforced, by default: the tree has never been
# run through rustfmt, and reformatting it wholesale would bury every replayed
# upstream hunk under layout changes.
set -u

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
# The pinned export is compared file by file with the commit, so nothing the
# gate runs may leave bytecode in it or read bytecode for it from a pycache
# prefix the comparison does not see; git ignores `git replace` for the pin.
export PYTHONDONTWRITEBYTECODE=1
unset PYTHONPYCACHEPREFIX
export GIT_NO_REPLACE_OBJECTS=1
LOG_DIR=${GATE_LOG_DIR:-target/gate}
mkdir -p "$LOG_DIR"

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
CLIPPY_WARNING_CEILING=367

failed=0
declare -a summary

note() { summary+=("$(printf '%-16s %s' "$1" "$2")"); }

run() {
    local name=$1
    shift
    "$@" > "$LOG_DIR/$name.log" 2>&1
}

# --- rustfmt --------------------------------------------------------------
run fmt cargo fmt --all --check
fmt_rc=$?
fmt_files=$(grep '^Diff in ' "$LOG_DIR/fmt.log" | sed -E 's/^Diff in (.*):[0-9]+:$/\1/' | sort -u | wc -l)
if [ "$fmt_rc" -eq 0 ]; then
    note "fmt" "PASS"
elif [ "${GATE_FMT:-report}" = "strict" ]; then
    note "fmt" "FAIL ($fmt_files files differ)"
    failed=1
else
    note "fmt" "not enforced ($fmt_files files differ from rustfmt)"
fi

# --- clippy ---------------------------------------------------------------
run clippy cargo clippy --workspace --all-targets --message-format=short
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

# --- cargo test -----------------------------------------------------------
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

# --- the runtime crate has no Python in it --------------------------------
run tree cargo tree -p protocore
tree_rc=$?
pyo3_lines=$(grep -c 'pyo3' "$LOG_DIR/tree.log")
if [ "$tree_rc" -ne 0 ]; then
    note "pyo3 boundary" "FAIL (cargo tree exit $tree_rc)"
    failed=1
elif [ "$pyo3_lines" -ne 0 ]; then
    note "pyo3 boundary" "FAIL (cargo tree -p protocore names pyo3 $pyo3_lines times)"
    failed=1
else
    note "pyo3 boundary" "PASS (no pyo3 in cargo tree -p protocore)"
fi

# --- the upstream suite at the pin ----------------------------------------
upstream_args=()
if [ -n "${GATE_SKIP_BUILD:-}" ]; then
    upstream_args+=(--skip-build)
fi
run upstream env -u VIRTUAL_ENV python3 export/scripts/run_upstream_tests.py "${upstream_args[@]}"
upstream_rc=$?
upstream_block=$(sed -n '/^== upstream gate ==$/,$p' "$LOG_DIR/upstream.log")
if [ "$upstream_rc" -eq 0 ]; then
    note "upstream tests" "PASS"
else
    note "upstream tests" "FAIL (exit $upstream_rc)"
    failed=1
fi

# --- generated files and the exported surface ----------------------------
# Run with the gate venv's interpreter: the stub and surface checks import the
# wheel the upstream step installed there, and the character tables come from
# the standard library of the Python the wheel is built for.
gate_py=.venv-isolated/bin/python
check() {
    local name=$1
    shift
    if [ ! -x "$gate_py" ]; then
        note "$name" "FAIL (no $gate_py; the upstream step creates it)"
        failed=1
        return
    fi
    run "$name" env -u VIRTUAL_ENV "$gate_py" "$@"
    local rc=$?
    local last
    last=$(grep -v '^[[:space:]]*$' "$LOG_DIR/$name.log" | tail -n 1 | cut -c1-90)
    if [ "$rc" -eq 0 ]; then
        note "$name" "PASS ($last)"
    else
        note "$name" "FAIL (exit $rc, see $LOG_DIR/$name.log)"
        failed=1
    fi
}
check rc_catalog export/scripts/extract_rc_catalog.py --check
check runtime_consts export/scripts/gen_runtime_constants.py --check
check html_entities export/scripts/gen_html_entities.py --check
check source_map export/scripts/gen_source_map.py --check
check model_meta export/scripts/gen_model_meta.py --check
check native_stubs export/scripts/gen_native_stubs.py --check
check surface export/scripts/check_surface.py ''
check source_shape export/scripts/check_source_shape.py
check third_party scripts/gen_third_party_licenses.py --check

echo "== gate =="
echo "head             $(git rev-parse --short HEAD)$(git diff --quiet HEAD -- || echo ' (with uncommitted changes)')"
echo "pin              $pin_sha"
printf '%s\n' "${summary[@]}"
echo "logs             $LOG_DIR/"
if [ -n "$upstream_block" ]; then
    echo
    echo "$upstream_block"
fi
echo
if [ "$failed" -eq 0 ]; then
    echo "gate             PASS"
else
    echo "gate             FAIL"
fi
exit "$failed"
