#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The x86_64 wheel a release ships, built here the way the CI's `wheels` job
# builds it: maturin in the quay.io/pypa/manylinux_2_28_x86_64 container,
# abi3 (cp312+), the toolchain of rust-toolchain.toml, then `auditwheel show`.
#
#   scripts/gate_manylinux.sh                  # release wheel (no features)
#   scripts/gate_manylinux.sh --features gate  # the gate's wheel (bridge test aids)
#   GATE_MANYLINUX_OUT=dist scripts/gate_manylinux.sh
#
# Needs docker. The container runs as the calling user; its cargo home, rustup
# home and target directory are under target/manylinux/, so a second run only
# compiles what changed. The wheel lands in $GATE_MANYLINUX_OUT (default
# target/manylinux/wheels/<release|features>/). Exit status: maturin's, or 1
# when auditwheel does not call the wheel manylinux_2_28.
set -euo pipefail

cd "$(dirname "$0")/.."
image=${GATE_MANYLINUX_IMAGE:-quay.io/pypa/manylinux_2_28_x86_64}
features=""
kind=release
if [ "${1:-}" = "--features" ] && [ -n "${2:-}" ]; then
    features=$2
    kind=$2
fi
out=${GATE_MANYLINUX_OUT:-target/manylinux/wheels/$kind}
toolchain=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
maturin_version=1.15.0
mkdir -p target/manylinux/home "$out"
rm -f "$out"/*.whl

docker run --rm --user "$(id -u):$(id -g)" \
    -e HOME=/io/target/manylinux/home \
    -e CARGO_HOME=/io/target/manylinux/home/cargo \
    -e RUSTUP_HOME=/io/target/manylinux/home/rustup \
    -e CARGO_TARGET_DIR=/io/target/manylinux/cargo \
    -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    -e CARGO_TERM_COLOR=never \
    -v "$PWD:/io" -w /io "$image" bash -euc '
        export PATH=$CARGO_HOME/bin:$HOME/.local/bin:$PATH
        if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
            curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none --no-modify-path
        fi
        rustup toolchain install '"$toolchain"' --profile minimal >/dev/null
        if [ "$(maturin --version 2>/dev/null)" != "maturin '"$maturin_version"'" ]; then
            /opt/python/cp312-cp312/bin/python -m pip install -q --user "maturin=='"$maturin_version"'" auditwheel==6.8.2
        fi
        echo "glibc $(ldd --version | head -n1)"
        maturin build --release --locked --compatibility manylinux_2_28 \
            -i /opt/python/cp312-cp312/bin/python '"${features:+--features $features}"' --out '"$out"'
        for wheel in '"$out"'/*.whl; do
            auditwheel show "$wheel"
        done
    ' | tee "$out/build.log"

wheel=$(ls "$out"/*.whl)
case "$wheel" in
    *-cp312-abi3-manylinux_2_28_x86_64.whl) ;;
    *) echo "unexpected wheel name: $wheel" >&2; exit 1 ;;
esac
# auditwheel wraps its lines; read the report as one.
if ! tr -s '\n ' '  ' < "$out/build.log" | grep -q 'consistent with the following platform tag: "manylinux_2_28_x86_64"'; then
    echo "auditwheel does not call $wheel manylinux_2_28_x86_64" >&2
    exit 1
fi
echo "wheel $wheel"
