#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The tools a CI job needs, at the versions scripts/gate_pins.sh pins, each
# download checked against its sha256 before it is used:
#
#   GATE_TOOLS="uv rust maturin" GATE_TOOLS_PYTHONS="3.12.13 3.13.12" scripts/gate_tools.sh
#
# GATE_TOOLS (space-separated):
#   uv          uv into $HOME/.local/bin, from its release archive
#   rust        rustup (rustup-init of the pinned version; the rustup binary and
#               its proxies in $CARGO_HOME/bin must be that file, or they are
#               installed again), the toolchain of rust-toolchain.toml with
#               rustfmt and clippy, the targets of GATE_TOOLS_RUST_TARGETS
#   nightly     the pinned nightly (GATE_NIGHTLY) with miri and rust-src
#   maturin     maturin and auditwheel, by sha256 of every file (export/gate/build_tools.lock)
#   python      python3 for the gate's own scripts: a venv of reference_env.toml's
#               `python` (installed by uv) with PyYAML (by hash), first on PATH -
#               the scripts need 3.12 or later, check_workflow.py reads YAML
# GATE_TOOLS_PYTHONS: interpreters for uv to install; each must be in
# export/gate/reference_env.toml. GATE_TOOLS_DOWNLOADS: where downloads are
# kept between jobs (default $HOME/.cache/gate-tools); a kept file is checked
# again on every use. The script prints every version it leaves, and with
# GITHUB_PATH set it adds the directories to the job's PATH. In a CI container
# (scripts/gate_container.sh) HOME is the job's own and is thrown away after
# it; CARGO_HOME and RUSTUP_HOME are the cache of the job's trust class.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/gate_pins.sh
. scripts/gate_pins.sh
tools=" ${GATE_TOOLS:-} "
want() { [[ "$tools" == *" $1 "* ]]; }
downloads=${GATE_TOOLS_DOWNLOADS:-$HOME/.cache/gate-tools}
cargo_home=${CARGO_HOME:-$HOME/.cargo}
bin=$HOME/.local/bin
mkdir -p "$downloads" "$bin"
export PATH="$HOME/.local/gate-python/bin:$bin:$cargo_home/bin:$PATH"

sha256_of() { sha256sum "$1" | cut -d' ' -f1; }

# fetch <url> <sha256> <file>: the file, downloaded once and checked on every use.
fetch() {
    local url=$1 sha=$2 file=$downloads/$3
    if [ ! -f "$file" ] || [ "$(sha256_of "$file")" != "$sha" ]; then
        rm -f "$file"
        curl -sSfL --retry 3 -o "$file.part" "$url"
        if [ "$(sha256_of "$file.part")" != "$sha" ]; then
            echo "gate_tools: $url: sha256 $(sha256_of "$file.part"), pinned $sha" >&2
            rm -f "$file.part"
            exit 1
        fi
        mv "$file.part" "$file"
    fi
    echo "$file"
}

if want uv || want maturin || want python || [ -n "${GATE_TOOLS_PYTHONS:-}" ]; then
    archive=$(fetch "https://github.com/astral-sh/uv/releases/download/$GATE_UV_VERSION/uv-x86_64-unknown-linux-gnu.tar.gz" \
                    "$GATE_UV_SHA256_X86_64" "uv-$GATE_UV_VERSION-x86_64-unknown-linux-gnu.tar.gz")
    tar -xzf "$archive" -C "$bin" --strip-components=1 uv-x86_64-unknown-linux-gnu/uv uv-x86_64-unknown-linux-gnu/uvx
    [ "$("$bin/uv" --version | cut -d' ' -f2)" = "$GATE_UV_VERSION" ] || { echo "gate_tools: uv is not $GATE_UV_VERSION" >&2; exit 1; }
    echo "tool uv $GATE_UV_VERSION (sha256 ${GATE_UV_SHA256_X86_64:0:16})"
fi

for version in ${GATE_TOOLS_PYTHONS:-}; do
    python3 - "$version" <<'EOF'
import sys, tomllib
env = tomllib.load(open("export/gate/reference_env.toml", "rb"))
versions = [env["python"], *env.get("matrix", [])]
if sys.argv[1] not in versions:
    raise SystemExit(f"gate_tools: {sys.argv[1]} is not in reference_env.toml ({versions})")
EOF
    uv python install -q "$version"
    echo "tool python $version ($(uv python find "$version"))"
done

if want rust || want nightly; then
    rustup_ok() {
        local rustup=$cargo_home/bin/rustup proxy
        [ -f "$rustup" ] && [ "$(sha256_of "$rustup")" = "$GATE_RUSTUP_SHA256_X86_64" ] || return 1
        for proxy in cargo rustc rustdoc rustfmt cargo-fmt cargo-clippy clippy-driver cargo-miri rust-gdb rust-gdbgui \
                     rust-lldb rust-analyzer; do
            [ ! -e "$cargo_home/bin/$proxy" ] || cmp -s "$rustup" "$cargo_home/bin/$proxy" || return 1
        done
    }
    if ! rustup_ok; then
        init=$(fetch "https://static.rust-lang.org/rustup/archive/$GATE_RUSTUP_VERSION/x86_64-unknown-linux-gnu/rustup-init" \
                     "$GATE_RUSTUP_SHA256_X86_64" "rustup-init-$GATE_RUSTUP_VERSION-x86_64-unknown-linux-gnu")
        cp "$init" "$HOME/rustup-init" && chmod +x "$HOME/rustup-init"
        "$HOME/rustup-init" -y -q --profile minimal --default-toolchain none --no-modify-path \
            --no-update-default-toolchain > "$HOME/rustup-init.log" 2>&1 || { cat "$HOME/rustup-init.log" >&2; exit 1; }
        rm -f "$HOME/rustup-init"
        rustup_ok || { echo "gate_tools: $cargo_home/bin holds a rustup that is not rustup-init $GATE_RUSTUP_VERSION" >&2; exit 1; }
    fi
    rustup set auto-self-update disable > /dev/null 2>&1
    echo "tool $(rustup --version 2>/dev/null) (rustup-init sha256 ${GATE_RUSTUP_SHA256_X86_64:0:16})"
fi
if want rust; then
    channel=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
    rustup toolchain install "$channel" --profile minimal --component rustfmt --component clippy > /dev/null
    for target in ${GATE_TOOLS_RUST_TARGETS:-}; do
        rustup target add --toolchain "$channel" "$target" > /dev/null
    done
    echo "tool $(rustc "+$channel" -V); $(cargo "+$channel" -V)${GATE_TOOLS_RUST_TARGETS:+; targets $GATE_TOOLS_RUST_TARGETS}"
fi
if want nightly; then
    rustup toolchain install "$GATE_NIGHTLY" --profile minimal --component miri --component rust-src > /dev/null
    echo "tool $(rustc "+$GATE_NIGHTLY" -V) (miri, rust-src)"
fi

if want maturin; then
    # maturin and auditwheel with their dependencies, only the files of export/gate/build_tools.lock (by sha256, wheels
    # only), in a venv of their own on the gate's interpreter; the two commands are linked into $bin.
    reference=$(sed -n 's/^python = "\(.*\)"$/\1/p' export/gate/reference_env.toml)
    uv python install -q "$reference"
    uv venv -q --allow-existing --python "$reference" "$HOME/.local/gate-build-tools"
    uv pip sync -q --python "$HOME/.local/gate-build-tools/bin/python" --require-hashes --no-build export/gate/build_tools.lock
    ln -sf "$HOME/.local/gate-build-tools/bin/maturin" "$bin/maturin"
    ln -sf "$HOME/.local/gate-build-tools/bin/auditwheel" "$bin/auditwheel"
    [ "$(maturin --version)" = "maturin $GATE_MATURIN_VERSION" ] || { echo "gate_tools: maturin is not $GATE_MATURIN_VERSION" >&2; exit 1; }
    [ "$(auditwheel --version | head -n1 | cut -d' ' -f2)" = "$GATE_AUDITWHEEL_VERSION" ] \
        || { echo "gate_tools: auditwheel is not $GATE_AUDITWHEEL_VERSION" >&2; exit 1; }
    echo "tool $(maturin --version); auditwheel $GATE_AUDITWHEEL_VERSION (export/gate/build_tools.lock, sha256 $(sha256_of export/gate/build_tools.lock | cut -c1-16))"
fi

if want python; then
    reference=$(sed -n 's/^python = "\(.*\)"$/\1/p' export/gate/reference_env.toml)
    uv python install -q "$reference"
    uv venv -q --allow-existing --python "$reference" "$HOME/.local/gate-python"
    requirement=$HOME/.local/gate-python/requirements.txt
    echo "pyyaml==$GATE_PYYAML_VERSION --hash=sha256:$GATE_PYYAML_SHA256 --hash=sha256:$GATE_PYYAML_SHA256_CP312 --hash=sha256:$GATE_PYYAML_SHA256_CP314" \
        > "$requirement"
    uv pip install -q --python "$HOME/.local/gate-python/bin/python" --only-binary :all: --require-hashes -r "$requirement"
    echo "tool python3 $("$HOME/.local/gate-python/bin/python3" -c 'import sys, yaml; print(sys.version.split()[0], "PyYAML", yaml.__version__)')"
fi

if [ -n "${GITHUB_PATH:-}" ]; then
    { echo "$cargo_home/bin"; echo "$bin"; [ ! -d "$HOME/.local/gate-python/bin" ] || echo "$HOME/.local/gate-python/bin"; } >> "$GITHUB_PATH"
fi
