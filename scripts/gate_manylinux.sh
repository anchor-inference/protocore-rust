#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The wheels a release ships, built in docker the way the CI's `wheels` job
# builds them: maturin in the manylinux_2_28 container (glibc 2.28), abi3
# (cp312+), fat LTO, the toolchain of rust-toolchain.toml, then `auditwheel
# show` must call the wheel manylinux_2_28_<arch>.
#
#   scripts/gate_manylinux.sh                          # x86_64 release wheel (no features)
#   scripts/gate_manylinux.sh --features gate          # the gate's wheel (bridge test aids)
#   scripts/gate_manylinux.sh --arch aarch64           # aarch64, cross-compiled
#   GATE_MANYLINUX_OUT=dist/x scripts/gate_manylinux.sh
#
# x86_64 builds in quay.io/pypa/manylinux_2_28_x86_64; aarch64 in
# ghcr.io/rust-cross/manylinux_2_28-cross:aarch64 (the image maturin-action
# uses: a cross gcc with the manylinux_2_28 sysroot). The container runs as
# the calling user; its cargo home, rustup home and target directory are under
# target/manylinux/<arch>/, so a second run only compiles what changed.
# GATE_DOCKER_ARGS adds arguments to `docker run` (the CI gives the container
# --memory and --cpus: it runs under dockerd, outside the runner's limits).
# The wheel lands in $GATE_MANYLINUX_OUT (default
# target/manylinux/wheels/<arch>/<release|features>/). Exit status: maturin's,
# or 1 when the wheel's name or auditwheel's tag is not manylinux_2_28_<arch>.
set -euo pipefail

cd "$(dirname "$0")/.."
arch=x86_64
features=""
while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?}; shift 2 ;;
        --features) features=${2:?}; shift 2 ;;
        *) echo "usage: scripts/gate_manylinux.sh [--arch x86_64|aarch64] [--features <features>]" >&2; exit 2 ;;
    esac
done
case "$arch" in
    x86_64) image=${GATE_MANYLINUX_IMAGE:-quay.io/pypa/manylinux_2_28_x86_64}; target_args="" ;;
    aarch64) image=${GATE_MANYLINUX_IMAGE:-ghcr.io/rust-cross/manylinux_2_28-cross:aarch64}
             target_args="--target aarch64-unknown-linux-gnu" ;;
    *) echo "gate_manylinux: no build for $arch (x86_64, aarch64)" >&2; exit 2 ;;
esac
kind=${features:-release}
out=${GATE_MANYLINUX_OUT:-target/manylinux/wheels/$arch/$kind}
toolchain=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
maturin_version=1.15.0
auditwheel_version=6.8.2
work=target/manylinux/$arch
mkdir -p "$work/home" "$out"
rm -f "$out"/*.whl

# shellcheck disable=SC2086 # GATE_DOCKER_ARGS is a list of arguments
docker run --rm --label protocore-rust-ci ${GATE_DOCKER_ARGS:-} --user "$(id -u):$(id -g)" \
    -e HOME="/io/$work/home" \
    -e CARGO_HOME="/io/$work/home/cargo" \
    -e RUSTUP_HOME="/io/$work/home/rustup" \
    -e CARGO_TARGET_DIR="/io/$work/cargo" \
    -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    -e CARGO_TERM_COLOR=never \
    -e TOOLCHAIN="$toolchain" -e MATURIN_VERSION="$maturin_version" -e AUDITWHEEL_VERSION="$auditwheel_version" \
    -e TARGET_ARGS="$target_args" -e FEATURES="$features" -e OUT="$out" \
    -v "$PWD:/io" -w /io "$image" bash -euc '
        export PATH=$CARGO_HOME/bin:$HOME/.local/bin:$PATH
        if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
            curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none --no-modify-path
        fi
        rustup toolchain install "$TOOLCHAIN" --profile minimal >/dev/null
        [ -z "$TARGET_ARGS" ] || rustup target add --toolchain "$TOOLCHAIN" aarch64-unknown-linux-gnu >/dev/null
        # CPython 3.12 of the build machine runs maturin and auditwheel (/opt/python of the cross image is aarch64).
        if [ -z "$TARGET_ARGS" ]; then py=/opt/python/cp312-cp312/bin/python; else py=python3.12; fi
        if [ "$(maturin --version 2>/dev/null)" != "maturin $MATURIN_VERSION" ] \
                || [ "$("$py" -m auditwheel --version 2>/dev/null | cut -d" " -f2)" != "$AUDITWHEEL_VERSION" ]; then
            "$py" -m pip install -q --user "maturin==$MATURIN_VERSION" "auditwheel==$AUDITWHEEL_VERSION"
        fi
        echo "glibc $(ldd --version | head -n1)"
        # shellcheck disable=SC2086
        maturin build --release --locked --compatibility manylinux_2_28 $TARGET_ARGS \
            -i python3.12 ${FEATURES:+--features "$FEATURES"} --out "$OUT"
        for wheel in "$OUT"/*.whl; do
            "$py" -m auditwheel show "$wheel"
        done
    ' | tee "$out/build.log"

wheels=("$out"/*.whl)
if [ "${#wheels[@]}" -ne 1 ] || [ ! -f "${wheels[0]}" ]; then
    echo "gate_manylinux: $out holds ${#wheels[@]} wheels, one expected" >&2
    exit 1
fi
case "${wheels[0]}" in
    *-cp312-abi3-manylinux_2_28_"$arch".whl) ;;
    *) echo "gate_manylinux: ${wheels[0]} is not a cp312-abi3 manylinux_2_28_$arch wheel" >&2; exit 1 ;;
esac
# auditwheel wraps its lines; read the report as one.
if ! tr -s '\n ' '  ' < "$out/build.log" \
        | grep -q "consistent with the following platform tag: \"manylinux_2_28_$arch\""; then
    echo "gate_manylinux: auditwheel does not call ${wheels[0]} manylinux_2_28_$arch" >&2
    exit 1
fi
echo "wheel ${wheels[0]}"
