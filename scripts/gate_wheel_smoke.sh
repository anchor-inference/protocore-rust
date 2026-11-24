#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Smoke of the release wheel of a build on one interpreter of its
# architecture, with only the wheel and its dependencies installed:
# export/scripts/gate_wheel_smoke.py. The build's directory is checked against
# its manifest first (export/scripts/gate_manifest.py verify), in the
# container that installs the wheel.
#
#   scripts/gate_wheel_smoke.sh x86_64 cp312 <build dir>     # e.g. the wheels-x86_64 artifact
#   scripts/gate_wheel_smoke.sh aarch64 cp314 <build dir>    # wheels-aarch64
#
# x86_64: in a container of GATE_IMAGE_X86_64 (manylinux_2_28, glibc 2.28,
# CPython from /opt/python) that sees only the build directory (read-only)
# and the two scripts: a fresh venv, pip installs the wheel. aarch64 on an
# x86_64 machine: under QEMU user mode, without touching the host's
# binfmt_misc. The root filesystem of GATE_IMAGE_AARCH64 is unpacked once per
# digest into the trust class's cache (scripts/gate_container.sh --cache-dir);
# then, in a container of GATE_IMAGE_X86_64 (scripts/gate_container.sh, slot
# `smoke`) that sees it read-only, uv installs the wheel and its aarch64
# dependencies into a fresh directory, and qemu-aarch64-static (checked by
# sha256, scripts/gate_pins.sh) runs the image's python on it. Images by
# digest; GATE_DOCKER_ARGS adds arguments to `docker run`. Exit status: the
# smoke's.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/gate_pins.sh
. scripts/gate_pins.sh
if [ $# -ne 3 ]; then
    echo "usage: scripts/gate_wheel_smoke.sh <x86_64|aarch64> <cp312|cp313|cp314|cp315> <build dir>" >&2
    exit 2
fi
arch=$1 py=$2 dist=$3
case "$py" in cp312|cp313|cp314|cp315) ;; *) echo "gate_wheel_smoke: no interpreter $py" >&2; exit 2 ;; esac
[ -d "$dist" ] || { echo "gate_wheel_smoke: no build directory $dist" >&2; exit 2; }
dist=$(cd "$dist" && pwd)
wheels=("$dist"/release/*.whl)
[ "${#wheels[@]}" -eq 1 ] && [ -f "${wheels[0]}" ] || { echo "gate_wheel_smoke: $dist/release holds no one wheel" >&2; exit 1; }
wheel=release/$(basename "${wheels[0]}")
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}

case "$arch" in
x86_64)
    # The two scripts the container sees, staged where scripts/gate_container.sh keeps a job's own files: under
    # RUNNER_TEMP, which the runner empties after the job (a checkout of the smoke job has no target/).
    scratch=${RUNNER_TEMP:-$PWD/target/ci-job}
    mkdir -p "$scratch"
    stage=$(mktemp -d "$scratch/smoke-XXXXXX")
    trap 'rm -rf "$stage"' EXIT
    cp export/scripts/gate_wheel_smoke.py export/scripts/gate_manifest.py "$stage/"
    docker image inspect "$GATE_IMAGE_X86_64" > /dev/null 2>&1 || docker pull -q "$GATE_IMAGE_X86_64" > /dev/null
    echo "container $GATE_IMAGE_X86_64 (smoke $arch $py)"
    # shellcheck disable=SC2086 # GATE_DOCKER_ARGS is a list of arguments
    docker run --rm --init --label protocore-rust-ci --label "protocore-rust-ci-runner=${RUNNER_NAME:-none}" --user "$(id -u):$(id -g)" --cap-drop=ALL \
        --security-opt=no-new-privileges --pids-limit=4096 ${GATE_DOCKER_ARGS:-} -e HOME=/tmp/home \
        -v "$stage:/io:ro" -v "$dist:/dist:ro" "$GATE_IMAGE_X86_64" bash -euc "
        /opt/python/cp312-cp312/bin/python /io/gate_manifest.py verify /dist --commit $commit
        /opt/python/$py-$py/bin/python -m venv /tmp/venv
        /tmp/venv/bin/python -m pip install -q --disable-pip-version-check /dist/$wheel
        cd /tmp && /tmp/venv/bin/python -P /io/gate_wheel_smoke.py
    "
    ;;
aarch64)
    cache=$(scripts/gate_container.sh --cache-dir)
    docker image inspect "$GATE_IMAGE_AARCH64" > /dev/null 2>&1 \
        || docker pull -q --platform linux/arm64 "$GATE_IMAGE_AARCH64" > /dev/null
    digest=${GATE_IMAGE_AARCH64##*@sha256:}
    rootfs=$cache/qemu/rootfs-${digest:0:16}
    if [ ! -f "$rootfs/.complete" ]; then
        # The image's directories are read-only to their owner (/usr/lib64 is 0555): made writable, so that the
        # cache can be removed again.
        [ ! -d "$cache/qemu" ] || chmod -R u+rwX "$cache/qemu"
        rm -rf "$cache/qemu"
        mkdir -p "$rootfs"
        cid=$(docker create --platform linux/arm64 --label protocore-rust-ci --label "protocore-rust-ci-runner=${RUNNER_NAME:-none}" "$GATE_IMAGE_AARCH64" true)
        docker export "$cid" | tar -x -C "$rootfs" --exclude='dev/*'
        docker rm "$cid" > /dev/null
        chmod -R u+rwX "$rootfs"
        touch "$rootfs/.complete"
    fi
    echo "rootfs $GATE_IMAGE_AARCH64 ($rootfs)"
    # shellcheck disable=SC2016 # expanded in the container
    GATE_SMOKE_PY=$py GATE_SMOKE_WHEEL=$wheel GATE_SMOKE_COMMIT=$commit \
        scripts/gate_container.sh --slot "smoke-$py" --tools uv --in dist="$dist" --in rootfs="$rootfs" -- bash -euc '
        . scripts/gate_pins.sh
        python3 export/scripts/gate_manifest.py verify /w/in/dist --commit "$GATE_SMOKE_COMMIT"
        qemu=$GATE_TOOLS_DOWNLOADS/qemu-aarch64-static-$GATE_QEMU_SHA256
        if [ ! -f "$qemu" ] || [ "$(sha256sum "$qemu" | cut -d" " -f1)" != "$GATE_QEMU_SHA256" ]; then
            curl -sSfL --retry 3 -o "$qemu.part" "$GATE_QEMU_URL"
            [ "$(sha256sum "$qemu.part" | cut -d" " -f1)" = "$GATE_QEMU_SHA256" ] \
                || { echo "gate_wheel_smoke: $GATE_QEMU_URL: wrong sha256" >&2; exit 1; }
            mv "$qemu.part" "$qemu"
        fi
        cp "$qemu" "$HOME/qemu-aarch64-static" && chmod +x "$HOME/qemu-aarch64-static"
        echo "tool qemu-aarch64-static (sha256 ${GATE_QEMU_SHA256:0:16})"
        version=$(sed -E "s/^cp3([0-9]+)$/3.\1/" <<< "$GATE_SMOKE_PY")
        # /opt/python/<py> is a link the image resolves in its own root; the interpreter is under /opt/_internal.
        python=$(find /w/in/rootfs/opt/_internal -maxdepth 3 -path "*/cpython-$version.[0-9]*/bin/python$version" \
                 ! -path "*nogil*" | head -n 1)
        [ -n "$python" ] || { echo "gate_wheel_smoke: no CPython $version in the aarch64 image" >&2; exit 1; }
        site=$HOME/site
        uv pip install -q --target "$site" --python-platform aarch64-manylinux_2_28 --python-version "$version" \
            --only-binary :all: "/w/in/dist/$GATE_SMOKE_WHEEL"
        cd "$site" && PYTHONPATH="$site" PYTHONDONTWRITEBYTECODE=1 \
            "$HOME/qemu-aarch64-static" -L /w/in/rootfs "$python" -P \
            /w/protocore-rust/export/scripts/gate_wheel_smoke.py --site "$site"
    '
    ;;
*)
    echo "gate_wheel_smoke: no smoke for $arch (x86_64, aarch64)" >&2
    exit 2
    ;;
esac
