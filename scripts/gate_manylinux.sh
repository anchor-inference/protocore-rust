#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The wheels a release ships, built the way the CI's `wheels` job builds them:
# maturin in the manylinux_2_28 container (glibc 2.28), abi3 (cp312+), fat
# LTO, the toolchain of rust-toolchain.toml, then `auditwheel show` must call
# the wheel manylinux_2_28_<arch>. Also the sdist.
#
#   scripts/gate_manylinux.sh                          # x86_64 release wheel (no features)
#   scripts/gate_manylinux.sh --features gate          # the gate's wheel (bridge test aids)
#   scripts/gate_manylinux.sh --arch aarch64           # aarch64, cross-compiled
#   scripts/gate_manylinux.sh --sdist                  # the sdist (maturin sdist in the x86_64 container)
#   GATE_MANYLINUX_OUT=dist/x scripts/gate_manylinux.sh
#
# x86_64 builds in GATE_IMAGE_X86_64 (quay.io/pypa/manylinux_2_28_x86_64),
# aarch64 in GATE_IMAGE_AARCH64_CROSS (ghcr.io/rust-cross/manylinux_2_28-cross,
# the image maturin-action uses: a cross gcc with the manylinux_2_28 sysroot),
# both by digest (scripts/gate_pins.sh), through scripts/gate_container.sh
# (slot `wheels-<arch>-<release|features|sdist>`, one per build, so that builds
# can run side by side: cargo's target directory under target/manylinux/<arch>/
# of the slot; rustup, maturin and auditwheel of the pinned versions). The
# wheel lands in $GATE_MANYLINUX_OUT (default
# target/manylinux/wheels/<arch>/<release|features|sdist>/) with build.log and
# build-info.json: the image, the toolchain and the tools' versions, the
# features - what export/scripts/gate_manifest.py puts in the manifest.
# Exit status: maturin's, or 1 when the wheel's name or auditwheel's tag is
# not manylinux_2_28_<arch>.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/gate_pins.sh
. scripts/gate_pins.sh
arch=x86_64
features=""
sdist=""
while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?}; shift 2 ;;
        --features) features=${2:?}; shift 2 ;;
        --sdist) sdist=1; shift ;;
        *) echo "usage: scripts/gate_manylinux.sh [--arch x86_64|aarch64] [--features <features>] [--sdist]" >&2; exit 2 ;;
    esac
done
case "$arch" in
    x86_64) image_key=x86_64; image=$GATE_IMAGE_X86_64; targets="" ;;
    aarch64) image_key=aarch64-cross; image=$GATE_IMAGE_AARCH64_CROSS; targets=aarch64-unknown-linux-gnu ;;
    *) echo "gate_manylinux: no build for $arch (x86_64, aarch64)" >&2; exit 2 ;;
esac
[ -z "$sdist" ] || [ "$arch" = x86_64 ] || { echo "gate_manylinux: the sdist is built on x86_64" >&2; exit 2; }
kind=${sdist:+sdist}
kind=${kind:-${features:-release}}
# A slot of its own per build (its cargo target directory and its container's files), so that builds run side by side.
slot_kind=${kind//[^a-z0-9_-]/-}
out=${GATE_MANYLINUX_OUT:-target/manylinux/wheels/$arch/$kind}
mkdir -p "$out"
rm -f "$out"/*.whl "$out"/*.tar.gz "$out/build-info.json"

# shellcheck disable=SC2016 # expanded in the container
GATE_TOOLS_RUST_TARGETS=$targets GATE_BUILD_ARCH=$arch GATE_BUILD_FEATURES=$features GATE_BUILD_SDIST=$sdist \
    GATE_BUILD_IMAGE=$image \
    scripts/gate_container.sh --image "$image_key" --slot "wheels-$arch-$slot_kind" --tools "uv rust maturin" --out out="$out" -- \
    bash -euc '
        toolchain=$(sed -n "s/^channel = \"\(.*\)\"$/\1/p" rust-toolchain.toml)
        export CARGO_TARGET_DIR=target/manylinux/$GATE_BUILD_ARCH/cargo
        glibc=$(ldd --version | head -n1)
        echo "glibc of the build container: $glibc"
        if [ -n "$GATE_BUILD_SDIST" ]; then
            maturin sdist --out /w/out/out
        else
            target_args=()
            [ -z "$GATE_TOOLS_RUST_TARGETS" ] || target_args=(--target "$GATE_TOOLS_RUST_TARGETS")
            maturin build --release --locked --compatibility manylinux_2_28 "${target_args[@]}" \
                -i python3.12 ${GATE_BUILD_FEATURES:+--features "$GATE_BUILD_FEATURES"} --out /w/out/out
            for wheel in /w/out/out/*.whl; do
                python3.12 export/scripts/gate_dist_stub.py finish "$wheel"
                auditwheel show "$wheel"
            done
        fi
        python3 - "$toolchain" "$glibc" > /w/out/out/build-info.json <<\EOF
import json, os, subprocess, sys
def out(*argv):
    return subprocess.run(argv, capture_output=True, text=True, check=True).stdout.strip()
print(json.dumps({
    "arch": os.environ["GATE_BUILD_ARCH"], "features": os.environ["GATE_BUILD_FEATURES"] or None,
    "sdist": bool(os.environ["GATE_BUILD_SDIST"]), "image": os.environ["GATE_BUILD_IMAGE"], "build_glibc": sys.argv[2],
    "rustc": out("rustc", "+" + sys.argv[1], "-V"), "cargo": out("cargo", "+" + sys.argv[1], "-V"),
    "rustup": out("rustup", "--version").splitlines()[0], "maturin": out("maturin", "--version"),
    "auditwheel": out("auditwheel", "--version").split()[1], "uv": out("uv", "--version"),
}, indent=1, sort_keys=True))
EOF
    ' 2>&1 | tee "$out/build.log"

if [ -n "$sdist" ]; then
    sdists=("$out"/*.tar.gz)
    [ "${#sdists[@]}" -eq 1 ] && [ -f "${sdists[0]}" ] || { echo "gate_manylinux: $out holds no one sdist" >&2; exit 1; }
    echo "sdist ${sdists[0]}"
    exit 0
fi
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
