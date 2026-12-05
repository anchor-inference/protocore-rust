#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The wheels of Windows and macOS, built and tested on a hosted runner of that
# platform (.github/workflows/platforms.yml), where there is no container to
# build in: the runner is a fresh machine per job.
#
#   scripts/gate_platform.sh tools <platform>                 # uv (by sha256), the interpreters, maturin, Rust
#   scripts/gate_platform.sh build <platform> <dir>           # <dir>/release/: the release wheel
#   scripts/gate_platform.sh build <platform> <dir> gate      # <dir>/gate/: the wheel with the bridge's test aids
#   scripts/gate_platform.sh smoke <platform> <dir> <python>  # the release wheel of <dir> on one interpreter
#   scripts/gate_platform.sh binding <platform> <dir> <pin>   # the binding's tests on the gate wheel of <dir>
#
# <platform>: win_amd64, macosx_11_0_arm64 or macosx_10_12_x86_64 - the
# platform tag of the wheel, which the build checks. The tools: uv of
# scripts/gate_pins.sh from its release archive, checked against its sha256;
# the interpreters by uv; maturin and auditwheel from export/gate/build_tools.lock
# by the sha256 of every file; the toolchain of rust-toolchain.toml by the
# runner's rustup (checked by rustup against the channel's manifest). The
# release wheel is built as the manylinux ones are (`--release --locked`, fat
# LTO, abi3 for CPython 3.12 and later, `gate_dist_stub.py finish`); macOS
# names its oldest release in MACOSX_DEPLOYMENT_TARGET (11.0 for arm64, the
# first that runs on it; 10.12 for x86_64, the oldest Rust 1.98 builds for).
# The gate wheel only feeds the binding's tests: it is built without LTO and
# with many codegen units, so it takes minutes instead of the release's link;
# its code is the same.
#
# smoke: in a fresh venv of <python> (a version of reference_env.toml), the
# release wheel with only its dependencies - export/scripts/gate_wheel_smoke.py -
# then with its extras openai, mcp and testing - export/scripts/gate_platform_smoke.py.
# binding: a venv of reference_env.toml's `python` with export/gate/requirements.lock
# (by hash), the gate wheel over it, and pytest on crates/protocore-py/tests with
# PROTOCORE_PINNED_TREE=<pin> (the upstream core checked out at export/UPSTREAM's
# commit). Every file of <dir> is checked against its manifest
# (export/scripts/gate_manifest.py verify) before it is installed.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/gate_pins.sh
. scripts/gate_pins.sh

usage() {
    echo "usage: scripts/gate_platform.sh tools|build|smoke|binding <platform> ..." >&2
    exit 2
}
[ $# -ge 2 ] || usage
action=$1 platform=$2
shift 2
case "$platform" in
    win_amd64)
        target=x86_64-pc-windows-msvc uv_target=x86_64-pc-windows-msvc uv_archive=zip uv_sha=$GATE_UV_SHA256_WIN_AMD64 ;;
    macosx_11_0_arm64)
        target=aarch64-apple-darwin uv_target=aarch64-apple-darwin uv_archive=tar.gz uv_sha=$GATE_UV_SHA256_MACOS_ARM64
        export MACOSX_DEPLOYMENT_TARGET=11.0 ;;
    macosx_10_12_x86_64)
        target=x86_64-apple-darwin uv_target=x86_64-apple-darwin uv_archive=tar.gz uv_sha=$GATE_UV_SHA256_MACOS_X86_64
        export MACOSX_DEPLOYMENT_TARGET=10.12 ;;
    *) echo "gate_platform: no platform $platform" >&2; exit 2 ;;
esac
windows=""
[ "$platform" != win_amd64 ] || windows=yes

# A venv keeps its programs in Scripts/ with .exe on Windows, in bin/ elsewhere.
venv_bin() { if [ -n "$windows" ]; then echo "$1/Scripts"; else echo "$1/bin"; fi; }
exe() { if [ -n "$windows" ]; then echo "$1.exe"; else echo "$1"; fi; }
sha256_of() {
    if command -v sha256sum > /dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

tools_dir=${GATE_PLATFORM_TOOLS:-$HOME/.local/gate-platform}
bin=$tools_dir/bin
export PATH="$bin:$PATH"
reference=$(sed -n 's/^python = "\(.*\)"$/\1/p' export/gate/reference_env.toml)
channel=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' pyproject.toml | head -n1)
commit=${GITHUB_SHA:-$(git rev-parse HEAD)}

tools() {
    mkdir -p "$bin"
    local archive=$tools_dir/uv-$GATE_UV_VERSION-$uv_target.$uv_archive
    if [ ! -f "$archive" ] || [ "$(sha256_of "$archive")" != "$uv_sha" ]; then
        curl -sSfL --retry 3 -o "$archive.part" \
            "https://github.com/astral-sh/uv/releases/download/$GATE_UV_VERSION/uv-$uv_target.$uv_archive"
        if [ "$(sha256_of "$archive.part")" != "$uv_sha" ]; then
            echo "gate_platform: uv-$uv_target.$uv_archive: sha256 $(sha256_of "$archive.part"), pinned $uv_sha" >&2
            exit 1
        fi
        mv "$archive.part" "$archive"
    fi
    if [ -n "$windows" ]; then
        unzip -o -q "$archive" uv.exe uvx.exe -d "$bin"
    else
        tar -xzf "$archive" -C "$bin" --strip-components=1 "uv-$uv_target/uv" "uv-$uv_target/uvx"
    fi
    [ "$(uv --version | cut -d' ' -f2)" = "$GATE_UV_VERSION" ] || { echo "gate_platform: uv is not $GATE_UV_VERSION" >&2; exit 1; }
    echo "tool uv $GATE_UV_VERSION ($uv_target, sha256 ${uv_sha:0:16})"
    local version
    for version in "$reference" $(sed -n 's/^matrix = \[\(.*\)\]$/\1/p' export/gate/reference_env.toml | tr -d '",'); do
        uv python install -q "$version"
        echo "tool python $version ($(uv python find "$version"))"
    done
    uv venv -q --allow-existing --python "$reference" "$tools_dir/build-tools"
    uv pip sync -q --python "$(venv_bin "$tools_dir/build-tools")/$(exe python)" --require-hashes --no-build \
        export/gate/build_tools.lock
    [ "$("$(venv_bin "$tools_dir/build-tools")/$(exe maturin)" --version)" = "maturin $GATE_MATURIN_VERSION" ] \
        || { echo "gate_platform: maturin is not $GATE_MATURIN_VERSION" >&2; exit 1; }
    echo "tool maturin $GATE_MATURIN_VERSION (export/gate/build_tools.lock, sha256 $(sha256_of export/gate/build_tools.lock | cut -c1-16))"
    rustup set auto-self-update disable > /dev/null 2>&1 || true
    rustup toolchain install "$channel" --profile minimal --target "$target" > /dev/null
    echo "tool $(rustup --version 2>/dev/null); $(rustc "+$channel" -V); $(cargo "+$channel" -V); target $target"
    if [ -n "${GITHUB_PATH:-}" ]; then
        echo "$bin" >> "$GITHUB_PATH"
    fi
}

# The directory of a build, made absolute (a Windows path of the runner is turned into a POSIX one).
absolute() {
    local path=$1
    if [ -n "$windows" ] && command -v cygpath > /dev/null; then path=$(cygpath -u "$path"); fi
    mkdir -p "$path"
    (cd "$path" && pwd)
}

build() {
    [ $# -ge 1 ] || usage
    local root kind features out wheel py
    root=$(absolute "$1")
    kind=${2:-release}
    case "$kind" in release) features="" ;; gate) features=gate ;; *) usage ;; esac
    out=$root/$kind
    rm -rf "$out" && mkdir -p "$out"
    py=$(uv python find "3.12")
    local maturin
    maturin="$(venv_bin "$tools_dir/build-tools")/$(exe maturin)"
    (
        export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target/platform/$platform}
        if [ "$kind" = gate ]; then
            # The test aids' wheel: no LTO and parallel codegen; it is never shipped.
            export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
        fi
        started=$SECONDS
        "$maturin" build --release --locked --target "$target" -i "$py" ${features:+--features "$features"} --out "$out"
        echo "gate_platform: maturin took $((SECONDS - started)) s ($platform $kind)"
    )
    local wheels=("$out"/*.whl)
    [ "${#wheels[@]}" -eq 1 ] && [ -f "${wheels[0]}" ] || { echo "gate_platform: $out holds ${#wheels[@]} wheels, one expected" >&2; exit 1; }
    wheel=${wheels[0]}
    case "$(basename "$wheel")" in
        "protocore_rust-$version-cp312-abi3-$platform.whl") ;;
        *) echo "gate_platform: $(basename "$wheel") is not protocore_rust-$version-cp312-abi3-$platform.whl" >&2; exit 1 ;;
    esac
    "$py" export/scripts/gate_dist_stub.py finish "$wheel"
    "$py" export/scripts/gate_dist_stub.py verify "$wheel"
    if [ -z "$windows" ]; then
        # The extension may link the system's libraries only: a wheel that needs a library of the build machine
        # would install everywhere and fail to import.
        local so linked
        so=$(mktemp -d)
        unzip -q -o "$wheel" 'protocore/_rs*.so' -d "$so"
        # The first name otool lists for a dylib is its own install name (@rpath/protocore._rs.abi3.so), not a
        # library it links.
        linked=$(otool -L "$so"/protocore/_rs*.so | tail -n +2 | awk '{print $1}' | grep -v '/protocore\._rs[.a-z0-9]*\.so$')
        echo "gate_platform: the extension links:" $linked
        if grep -vqE '^(/usr/lib/|/System/Library/)' <<< "$linked"; then
            echo "gate_platform: the extension links a library outside the system's" >&2
            exit 1
        fi
        rm -rf "$so"
    fi
    "$py" - "$platform" "$features" "$channel" "${ImageOS:-}" "${ImageVersion:-}" "$maturin" > "$out/build-info.json" <<\EOF
import json, platform as host, subprocess, sys
def out(*argv):
    return subprocess.run(argv, capture_output=True, text=True, check=True).stdout.strip()
tag, features, channel, image_os, image_version, maturin = sys.argv[1:]
print(json.dumps({
    "arch": tag, "features": features or None, "sdist": False,
    "image": f"github-hosted {image_os or host.system()} {image_version}".strip(), "build_os": host.platform(),
    "rustc": out("rustc", "+" + channel, "-V"), "cargo": out("cargo", "+" + channel, "-V"),
    "rustup": out("rustup", "--version").splitlines()[0], "maturin": out(maturin, "--version"),
    "uv": out("uv", "--version"),
}, indent=1, sort_keys=True))
EOF
    echo "wheel $wheel"
}

# A path as the programs of the platform read it: on Windows a requirement such as `<wheel>[extras]` is parsed by
# uv as a URL, and the POSIX path of Git Bash (/d/a/...) then names D:/d/a/..., so it is given as D:/a/... there.
native() { if [ -n "$windows" ]; then cygpath -m "$1"; else echo "$1"; fi; }

# A fresh venv of <python> under the job's temporary directory.
fresh_venv() {
    local where
    where=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/venv-XXXXXX")
    uv venv -q --python "$1" "$where/venv"
    echo "$where/venv"
}

smoke() {
    [ $# -eq 2 ] || usage
    local root python venv wheel scripts
    root=$(absolute "$1") python=$2
    uv run -q --no-project --python "$reference" export/scripts/gate_manifest.py verify "$root" --commit "$commit"
    wheel=$(echo "$root"/release/*.whl)
    [ -f "$wheel" ] || { echo "gate_platform: $root/release holds no one wheel" >&2; exit 1; }
    wheel=$(native "$wheel")
    venv=$(fresh_venv "$python")
    py="$(venv_bin "$venv")/$(exe python)"
    uv pip install -q --python "$py" "$wheel"
    # Run from a directory that holds nothing of this repository, with -P: the package can only come from the venv.
    scripts=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/smoke-XXXXXX")
    cp export/scripts/gate_wheel_smoke.py export/scripts/gate_platform_smoke.py "$scripts/"
    (cd "$scripts" && "$py" -P gate_wheel_smoke.py)
    uv pip install -q --python "$py" "$wheel[openai,mcp,testing]"
    (cd "$scripts" && "$py" -P gate_platform_smoke.py)
}

binding() {
    [ $# -eq 2 ] || usage
    local root pin venv wheel py status
    root=$(absolute "$1") pin=$(absolute "$2")
    uv run -q --no-project --python "$reference" export/scripts/gate_manifest.py verify "$root" --commit "$commit"
    wheel=$(echo "$root"/gate/*.whl)
    [ -f "$wheel" ] || { echo "gate_platform: $root/gate holds no one wheel" >&2; exit 1; }
    wheel=$(native "$wheel")
    [ -d "$pin/protocore" ] || { echo "gate_platform: no pinned checkout at $pin" >&2; exit 1; }
    venv=$(fresh_venv "$reference")
    py="$(venv_bin "$venv")/$(exe python)"
    uv pip sync -q --python "$py" --require-hashes --no-build export/gate/requirements.lock
    uv pip install -q --python "$py" --no-deps "$wheel"
    local utf8=""
    if [ -n "$windows" ]; then
        echo "$GATE_TZDATA_WINDOWS" > "$venv/tzdata.txt"
        uv pip install -q --python "$py" --require-hashes --no-deps --no-build -r "$(native "$venv/tzdata.txt")"
        # The tests read the repository's files and their children's output as UTF-8, which the locale of Windows
        # (cp1252) is not; the package itself names its encodings.
        utf8=1
    fi
    # As the gate runs them (run_upstream_tests.py, _binding_tests): the files of binding_quiet in
    # export/gate/shards.toml run afterwards, alone, in one process: in a worker that ran a share of the suite, the
    # thread that collects while their turns run held the GIL for most of each second.
    local quiet ignore=() alone=() name
    quiet=$("$py" -c 'import sys, tomllib; print(*tomllib.load(open(sys.argv[1], "rb"))["binding_quiet"])' \
        export/gate/shards.toml)
    for name in $quiet; do
        ignore+=("--ignore=crates/protocore-py/tests/$name")
        alone+=("crates/protocore-py/tests/$name")
    done
    status=0
    PYTHONUTF8=$utf8 PYTHONDONTWRITEBYTECODE=1 PROTOCORE_PINNED_TREE=$(native "$pin") "$py" -P -m pytest -q \
        -p no:cacheprovider --no-cov -n "${GATE_BINDING_JOBS:-4}" -rfE "${ignore[@]}" crates/protocore-py/tests \
        || status=$?
    PYTHONUTF8=$utf8 PYTHONDONTWRITEBYTECODE=1 PROTOCORE_PINNED_TREE=$(native "$pin") "$py" -P -m pytest -q \
        -p no:cacheprovider --no-cov -rfE "${alone[@]}" || status=$?
    return "$status"
}

case "$action" in
    tools) tools ;;
    build) build "$@" ;;
    smoke) smoke "$@" ;;
    binding) binding "$@" ;;
    *) usage ;;
esac
