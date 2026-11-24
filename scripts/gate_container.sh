#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# One command of a self-hosted CI job, in a container of its own: everything
# the repository's code runs (cargo, build.rs, maturin, the tests, the gate)
# runs here and not on the runner's machine.
#
#   scripts/gate_container.sh [--image gate|x86_64|aarch64-cross] [--slot <name>] [--tools "<GATE_TOOLS>"]
#       [--pythons "<versions>"] [--in <name>=<dir>]... [--out <name>=<dir>]... -- <command> [<argument>...]
#   scripts/gate_container.sh --cache-dir      # print the trust class's cache directory
#   scripts/gate_container.sh --handoff put|get <name> <dir>   # pass a directory between the jobs of one run
#
# What the container sees, and nothing else of the machine:
#   /w/protocore-rust      this checkout (read-write), its target/ replaced by
#                          the slot's target directory of the trust class
#   /w/protocore           the upstream checkout beside it, when there is one
#   /w/in/<name>           each --in directory, read-only
#   /w/out/<name>          each --out directory, read-write
#   /home/ci               HOME: empty, made for this command, thrown away after
#                          it (under RUNNER_TEMP, which the runner empties too)
#   /cache                 the cache of the trust class: CARGO_HOME, RUSTUP_HOME,
#                          uv's interpreters, checked downloads, the slots'
#                          target directories, the reference results of the pin's
#                          suite (gate-reference/, kept by their key: see
#                          run_upstream_tests.py), and uv's cache per image (uv
#                          keeps what it learnt of an interpreter - the glibc
#                          among it - by the interpreter's path, which every
#                          image shares)
# `--handoff` is how the jobs of one workflow run that share this machine pass
# files (the wheels the wheels job built) without a round trip through the
# artifact store: `put` copies <dir> under <cache>/handoff/<run id>/<name>, `get`
# copies it back to <dir> and exits 1 when this run left nothing of that name (the
# job then downloads the artifact, as it always could). Only a job of the same
# trust class reads it, and what it reads is verified against its manifest like the
# artifact is; a run's directories older than a day are removed by the next `put`.
# No docker socket, no HOME of the machine. The container runs as the calling
# user, with no capabilities, no-new-privileges, a pid limit, and the
# memory/CPU limits of GATE_DOCKER_ARGS.
#
# The image (scripts/gate_pins.sh, by digest): `gate` (the default,
# GATE_IMAGE_GATE, Debian with git, gcc and python3 in /usr/bin - the binding's
# tests run git with PATH=/usr/bin:/bin), `x86_64` (the manylinux_2_28 image)
# or `aarch64-cross` (the cross image of the aarch64 build).
#
# The trust class is GATE_CI_CLASS: `trusted` (a push to main, a tag: code
# already merged), `pr` (a pull request someone approved) or `local` (the
# default: a developer's machine). Each class has its own cache under
# GATE_CI_CACHE_ROOT/<class> (default target/ci-cache), so nothing a pull
# request's build leaves behind is read by a trusted build.
#
# Before the command, scripts/gate_tools.sh installs the --tools (and
# --pythons) into the job's HOME and the class's cache, each download checked
# against scripts/gate_pins.sh. The image (by digest) and the tools'
# versions are printed. GITHUB_STEP_SUMMARY is handed through; GATE_*, CI,
# GITHUB_SHA and the cargo settings of the job's environment too. With
# GITHUB_ENV set, GATE_CI_TARGET names the slot's target directory on the
# machine for the steps that follow (their logs are there). Exit status: the
# command's.
set -euo pipefail

cd "$(dirname "$0")/.."
# shellcheck source=scripts/gate_pins.sh
. scripts/gate_pins.sh

class=${GATE_CI_CLASS:-local}
case "$class" in
    trusted|pr|local) ;;
    *) echo "gate_container: GATE_CI_CLASS=$class is not trusted, pr or local" >&2; exit 2 ;;
esac
cache_root=${GATE_CI_CACHE_ROOT:-$PWD/target/ci-cache}
cache=$cache_root/$class
if [ "${1:-}" = "--cache-dir" ]; then
    mkdir -p "$cache"
    echo "$cache"
    exit 0
fi
if [ "${1:-}" = "--handoff" ]; then
    mode=${2:-} name=${3:-} dir=${4:-}
    [[ "$mode" =~ ^(put|get)$ ]] && [[ "$name" =~ ^[a-z0-9_-]+$ ]] && [ -n "$dir" ] && [ $# -eq 4 ] \
        || { echo "usage: scripts/gate_container.sh --handoff put|get <name> <dir>" >&2; exit 2; }
    [[ "${GITHUB_RUN_ID:-}" =~ ^[0-9]+$ ]] || { echo "gate_container: --handoff needs GITHUB_RUN_ID" >&2; exit 2; }
    handoff=$cache/handoff
    kept=$handoff/$GITHUB_RUN_ID/$name
    if [ "$mode" = put ]; then
        [ -d "$dir" ] || { echo "gate_container: --handoff put $name: no directory $dir" >&2; exit 2; }
        mkdir -p "$handoff/$GITHUB_RUN_ID"
        staged=$handoff/.staged-$$-$name
        rm -rf "$staged"
        cp -a "$dir/." "$staged"
        rm -rf "$kept"
        mv "$staged" "$kept"
        find "$handoff" -mindepth 1 -maxdepth 1 -mmin +1440 ! -name "$GITHUB_RUN_ID" -exec rm -rf {} + 2>/dev/null || true
        echo "handoff: $name kept on this machine for run $GITHUB_RUN_ID ($(du -sh "$kept" | cut -f1))"
        exit 0
    fi
    [ -d "$kept" ] || { echo "handoff: no $name from run $GITHUB_RUN_ID on this machine"; exit 1; }
    rm -rf "$dir"
    mkdir -p "$dir"
    if cp -a "$kept/." "$dir/"; then
        echo "handoff: $name taken from this machine (run $GITHUB_RUN_ID)"
        exit 0
    fi
    rm -rf "$dir"
    echo "handoff: $name could not be copied"
    exit 1
fi

image=$GATE_IMAGE_GATE
image_key=gate
slot=default
tools=""
pythons=""
mounts=()
while [ $# -gt 0 ]; do
    case "$1" in
        --image)
            case "${2:-}" in
                gate) image=$GATE_IMAGE_GATE ;;
                x86_64) image=$GATE_IMAGE_X86_64 ;;
                aarch64-cross) image=$GATE_IMAGE_AARCH64_CROSS ;;
            esac
            case "${2:-}" in
                gate|x86_64|aarch64-cross) image_key=$2 ;;
                *) echo "gate_container: no image ${2:-} (gate, x86_64, aarch64-cross)" >&2; exit 2 ;;
            esac
            shift 2 ;;
        --slot) slot=${2:?}; shift 2 ;;
        --tools) tools=${2?}; shift 2 ;;
        --pythons) pythons=${2?}; shift 2 ;;
        --in|--out)
            name=${2%%=*} dir=${2#*=}
            [[ "$name" =~ ^[a-z0-9_-]+$ ]] && [ -n "$dir" ] && [ "$dir" != "$2" ] \
                || { echo "gate_container: $1 $2 is not <name>=<dir>" >&2; exit 2; }
            if [ "$1" = "--in" ]; then
                [ -d "$dir" ] || { echo "gate_container: --in $2: no such directory" >&2; exit 2; }
                mounts+=(-v "$(cd "$dir" && pwd):/w/in/$name:ro")
            else
                mkdir -p "$dir"
                mounts+=(-v "$(cd "$dir" && pwd):/w/out/$name")
            fi
            shift 2 ;;
        --) shift; break ;;
        *) echo "gate_container: unknown option $1 (see the head of the script)" >&2; exit 2 ;;
    esac
done
[ $# -gt 0 ] || { echo "gate_container: no command after --" >&2; exit 2; }
[[ "$slot" =~ ^[a-z0-9_-]+$ ]] || { echo "gate_container: --slot $slot" >&2; exit 2; }

job=${RUNNER_TEMP:-$PWD/target/ci-job}/gate-container-$slot
target=$cache/target-$slot
rm -rf "$job"
mkdir -p "$job/home" "$cache/cargo" "$cache/rustup" "$cache/uv/$image_key" "$cache/uv-python" "$cache/downloads" \
    "$cache/gate-reference" "$target" target
# What the steps after this one upload is this run's, not an earlier run's.
rm -rf "$target"/gate-run-*.log "$target"/gate/*.log "$target"/gate/bench.json \
    "$target"/upstream-gate*/comparison.json "$target"/upstream-gate*/gate-trace.jsonl
[ -z "${GITHUB_ENV:-}" ] || echo "GATE_CI_TARGET=$target" >> "$GITHUB_ENV"

if [ -d ../protocore/.git ]; then
    mounts+=(-v "$(cd ../protocore && pwd):/w/protocore")
fi
envs=(-e HOME=/home/ci -e USER=ci -e LOGNAME=ci -e CARGO_HOME=/cache/cargo -e RUSTUP_HOME=/cache/rustup
      -e UV_CACHE_DIR="/cache/uv/$image_key" -e UV_PYTHON_INSTALL_DIR=/cache/uv-python -e GATE_TOOLS_DOWNLOADS=/cache/downloads
      -e GATE_TOOLS="$tools" -e GATE_TOOLS_PYTHONS="$pythons" -e GATE_CI_CLASS="$class"
      -e GATE_REFERENCE_CACHE=/cache/gate-reference -e GATE_CONTAINER_IMAGE="$image")
if [ -n "${GITHUB_STEP_SUMMARY:-}" ] && [ -f "$GITHUB_STEP_SUMMARY" ]; then
    mounts+=(-v "$GITHUB_STEP_SUMMARY:/w/summary.md")
    envs+=(-e GITHUB_STEP_SUMMARY=/w/summary.md)
fi
while IFS='=' read -r name _; do
    case "$name" in
        GATE_CI_CACHE_ROOT|GATE_CI_CLASS|GATE_TOOLS|GATE_TOOLS_PYTHONS|GATE_TOOLS_DOWNLOADS|GATE_REFERENCE_CACHE \
            |GATE_CONTAINER_IMAGE) ;;
        GATE_*|CI|GITHUB_ACTIONS|GITHUB_SHA|GITHUB_REF|GITHUB_EVENT_NAME|CARGO_BUILD_JOBS|CARGO_TERM_COLOR \
            |CARGO_INCREMENTAL|PYTHONDONTWRITEBYTECODE|GIT_NO_REPLACE_OBJECTS|PROTOCORE_*|RUST_BACKTRACE|MIRIFLAGS)
            envs+=(-e "$name") ;;
    esac
done < <(env)

docker image inspect "$image" > /dev/null 2>&1 || docker pull -q "$image" > /dev/null
echo "container $image (class $class, slot $slot; image id $(docker image inspect --format '{{.Id}}' "$image"))"
trap 'rm -rf "$job"' EXIT
status=0
# shellcheck disable=SC2086 # GATE_DOCKER_ARGS is a list of arguments
docker run --rm --init --label protocore-rust-ci --label "protocore-rust-ci-runner=${RUNNER_NAME:-none}" --user "$(id -u):$(id -g)" \
    --cap-drop=ALL --security-opt=no-new-privileges --pids-limit=16384 --shm-size=1g ${GATE_DOCKER_ARGS:-} \
    -v "$PWD:/w/protocore-rust" -v "$target:/w/protocore-rust/target" -v "$job/home:/home/ci" -v "$cache:/cache" \
    "${mounts[@]}" "${envs[@]}" -w /w/protocore-rust "$image" \
    bash -euc 'if command -v flock > /dev/null; then flock /cache/gate-tools.lock scripts/gate_tools.sh; else scripts/gate_tools.sh; fi
               export PATH="$HOME/.local/gate-python/bin:$HOME/.local/bin:$CARGO_HOME/bin:$PATH"
               exec "$@"' gate-container "$@" || status=$?
exit "$status"
