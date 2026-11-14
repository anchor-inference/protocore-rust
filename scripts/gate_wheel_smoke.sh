#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Smoke of a release wheel on one interpreter of its architecture, in the
# manylinux_2_28 image (glibc 2.28, CPython from /opt/python), with only the
# wheel and its dependencies installed: export/scripts/gate_wheel_smoke.py.
#
#   scripts/gate_wheel_smoke.sh x86_64 cp312 dist/x86_64/release/<wheel>.whl
#   scripts/gate_wheel_smoke.sh aarch64 cp314 dist/aarch64/release/<wheel>.whl
#
# x86_64: a fresh venv in a quay.io/pypa/manylinux_2_28_x86_64 container, pip
# installs the wheel. aarch64 on an x86_64 machine: under QEMU user mode
# without touching the host's binfmt_misc - the root filesystem of
# quay.io/pypa/manylinux_2_28_aarch64 is unpacked into target/qemu/, uv installs
# the wheel and its aarch64 dependencies into a fresh directory for that
# interpreter, and `qemu-aarch64-static -L <rootfs>` runs the image's python on
# it. qemu-aarch64-static (multiarch/qemu-user-static v7.2.0-1) is fetched
# once into target/tools/ and checked against its sha256.
# GATE_DOCKER_ARGS adds arguments to `docker run`. Exit status: the smoke's.
set -euo pipefail

cd "$(dirname "$0")/.."
if [ $# -ne 3 ]; then
    echo "usage: scripts/gate_wheel_smoke.sh <x86_64|aarch64> <cp312|cp313|cp314> <wheel>" >&2
    exit 2
fi
arch=$1 py=$2 wheel=$3
case "$py" in cp312|cp313|cp314) ;; *) echo "gate_wheel_smoke: no interpreter $py" >&2; exit 2 ;; esac
[ -f "$wheel" ] || { echo "gate_wheel_smoke: no wheel $wheel" >&2; exit 2; }
image=quay.io/pypa/manylinux_2_28_$arch
smoke=export/scripts/gate_wheel_smoke.py

case "$arch" in
x86_64)
    stage=$(mktemp -d "$PWD/target/smoke-XXXXXX")
    trap 'rm -rf "$stage"' EXIT
    cp "$wheel" "$smoke" "$stage/"
    # shellcheck disable=SC2086 # GATE_DOCKER_ARGS is a list of arguments
    docker run --rm --label protocore-rust-ci ${GATE_DOCKER_ARGS:-} -v "$stage:/io:ro" "$image" bash -euc "
        /opt/python/$py-$py/bin/python -m venv /tmp/venv
        /tmp/venv/bin/python -m pip install -q --disable-pip-version-check /io/*.whl
        cd /tmp && /tmp/venv/bin/python -P /io/gate_wheel_smoke.py
    "
    ;;
aarch64)
    qemu=target/tools/qemu-aarch64-static
    qemu_sha=dce64b2dc6b005485c7aa735a7ea39cb0006bf7e5badc28b324b2cd0c73d883f
    if [ ! -x "$qemu" ] || [ "$(sha256sum "$qemu" | cut -d' ' -f1)" != "$qemu_sha" ]; then
        mkdir -p target/tools
        curl -sSLfo "$qemu" https://github.com/multiarch/qemu-user-static/releases/download/v7.2.0-1/qemu-aarch64-static
        [ "$(sha256sum "$qemu" | cut -d' ' -f1)" = "$qemu_sha" ] || { echo "gate_wheel_smoke: $qemu: wrong sha256" >&2; exit 1; }
        chmod +x "$qemu"
    fi
    docker pull -q --platform linux/arm64 "$image" > /dev/null
    digest=$(docker image inspect --format '{{.Id}}' "$image" | cut -d: -f2 | cut -c1-16)
    rootfs=target/qemu/rootfs-$digest
    if [ ! -f "$rootfs/.complete" ]; then
        # The image's directories are read-only to their owner (/usr/lib64 is 0555): made writable, so that
        # rm -rf target (git clean, the runner's cleanup) can remove the tree again.
        [ ! -d target/qemu ] || chmod -R u+rwX target/qemu
        rm -rf target/qemu
        mkdir -p "$rootfs"
        cid=$(docker create --platform linux/arm64 --label protocore-rust-ci "$image" true)
        docker export "$cid" | tar -x -C "$rootfs" --exclude='dev/*'
        docker rm "$cid" > /dev/null
        chmod -R u+rwX "$rootfs"
        touch "$rootfs/.complete"
    fi
    version=$(sed -E 's/^cp3([0-9]+)$/3.\1/' <<< "$py")
    # /opt/python/<py> is a link the image resolves in its own root; the interpreter is under /opt/_internal.
    python=$(find "$rootfs/opt/_internal" -maxdepth 3 -path "*/cpython-$version.[0-9]*/bin/python$version" \
             ! -path '*nogil*' | head -n 1)
    [ -n "$python" ] || { echo "gate_wheel_smoke: no CPython $version in $image" >&2; exit 1; }
    site=$(mktemp -d "$PWD/target/smoke-$py-XXXXXX")
    trap 'rm -rf "$site"' EXIT
    uv pip install -q --target "$site" --python-platform aarch64-manylinux_2_28 --python-version "$version" \
        --only-binary :all: "$wheel"
    (cd "$site" && PYTHONPATH="$site" PYTHONDONTWRITEBYTECODE=1 \
        "$OLDPWD/$qemu" -L "$OLDPWD/$rootfs" "$OLDPWD/$python" -P \
        "$OLDPWD/$smoke" --site "$site")
    ;;
*)
    echo "gate_wheel_smoke: no smoke for $arch (x86_64, aarch64)" >&2
    exit 2
    ;;
esac
