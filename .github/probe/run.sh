#!/usr/bin/env bash
# Throwaway: run the binding suite ITER times as the platform gate does, count
# the runs in which the lock-order test failed.
set -uo pipefail
cd "$(dirname "$0")/../.."
wheel=$1 pin=$2 iters=$3
reference=$(sed -n 's/^python = "\(.*\)"$/\1/p' export/gate/reference_env.toml)
uv python install -q "$reference"
uv venv -q --python "$reference" /tmp/probe-venv
py=/tmp/probe-venv/bin/python
uv pip sync -q --python "$py" --require-hashes --no-build export/gate/requirements.lock
uv pip install -q --python "$py" --no-deps "$wheel"
ignore=()
for name in $("$py" -c 'import sys, tomllib; print(*tomllib.load(open(sys.argv[1], "rb"))["binding_quiet"])' export/gate/shards.toml); do
    ignore+=("--ignore=crates/protocore-py/tests/$name")
done
hits=0 fails=0
for i in $(seq 1 "$iters"); do
    start=$SECONDS
    PYTHONPATH=.github/probe PYTHONDONTWRITEBYTECODE=1 PROTOCORE_PINNED_TREE=$pin "$py" -P -m pytest -q \
        -p no:cacheprovider -p hangdump --no-cov -n "${JOBS:-4}" -rfE "${ignore[@]}" ${EXTRA:-} crates/protocore-py/tests \
        > /tmp/probe-run-$i.log 2>&1
    status=$?
    grep -E "lock_order|^FAILED|passed" /tmp/probe-run-$i.log | cut -c1-200
    if grep -q "test_host_code_reading_the_state_under_load_never_deadlocks" /tmp/probe-run-$i.log && grep -q "^FAILED.*lock_order" /tmp/probe-run-$i.log; then
        hits=$((hits + 1))
    fi
    [ "$status" -eq 0 ] || fails=$((fails + 1))
    echo "PROBE iteration $i status $status took $((SECONDS - start)) s hits so far $hits"
done
echo "PROBE RESULT iterations=$iters lock_order_hits=$hits failed_runs=$fails"
mkdir -p /tmp/hangdump
cp /tmp/probe-run-*.log /tmp/hangdump/ 2>/dev/null || true
