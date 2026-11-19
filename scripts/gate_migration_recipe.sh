#!/usr/bin/env bash
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# The host recipes of docs/migration.md, section 5, run as written against a
# release wheel, each in an empty directory and a fresh virtual environment:
#
#   scripts/gate_migration_recipe.sh <wheel>
#
# The host asks for protocore[openai,mcp]==<version> and, for its tests,
# protocore[testing]==<version>, as a host of the pin does. Each recipe - a uv
# project (uv lock, uv sync, uv sync --frozen), uv pip with an override, and
# pip in two commands - must install the wheel and no PyPI file of protocore,
# keep the extras' requirements (httpx, pytest), import the host, and pass the
# check that closes the section, taken from docs/migration.md itself. Needs uv
# and the network (the extras' requirements come from the package index).
# Exit status 0 when every recipe passed; the first that did not is named.
set -euo pipefail

cd "$(dirname "$0")/.."
if [ $# -ne 1 ] || [ ! -f "$1" ]; then
    echo "usage: scripts/gate_migration_recipe.sh <wheel>" >&2
    exit 2
fi
wheel=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
version=$(basename "$wheel" | cut -d- -f2)
python=${GATE_RECIPE_PYTHON:-3.12}
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/recipe-XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/vendor"
cp "$wheel" "$work/vendor/"
vendored=$work/vendor/$(basename "$wheel")
export UV_CACHE_DIR=$work/uv-cache PYTHONDONTWRITEBYTECODE=1
echo "recipes of docs/migration.md on $(basename "$wheel") (version $version), $(uv --version), python $python"

# The check the section ends with, as the document writes it.
check=$work/check.py
python3 - "$check" <<'PY'
import re, sys
text = open("docs/migration.md", encoding="utf-8").read()
start = text.index("## 5. ")
section = text[start:text.index("\n## 6. ", start)]
blocks = re.findall(r"```python\n(.*?)```", section, re.S)
if not blocks:
    raise SystemExit("docs/migration.md section 5 has no check")
open(sys.argv[1], "w", encoding="utf-8").write(blocks[-1])
PY

host() { # <dir>: a host that asks for the pin with the adapters' extras
    mkdir -p "$1/host_app"
    echo 'from protocore.providers.openai_compat import OpenAICompatibleProvider  # noqa: F401' \
        > "$1/host_app/__init__.py"
    cat > "$1/pyproject.toml" <<EOF
[project]
name = "host-app"
version = "0.1.0"
requires-python = ">=3.12"
dependencies = ["protocore[openai,mcp]==$version"]
[project.optional-dependencies]
test = ["protocore[testing]==$version"]
[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"
[tool.hatch.build.targets.wheel]
packages = ["host_app"]
EOF
}

verify() { # <name> <python of the environment>
    local name=$1 py=$2
    "$py" -P "$check" || { echo "FAILED $name: the check of docs/migration.md" >&2; exit 1; }
    "$py" -P - "$name" <<'PY' || { echo "FAILED $1" >&2; exit 1; }
import importlib.metadata as m, sys
import host_app, httpx, pytest, protocore._rs  # noqa: F401 - what the extras and the host bring
names = {d.metadata["Name"] for d in m.distributions()}
assert "protocore-rust" in names, sorted(names)
print(f"OK {sys.argv[1]}: protocore {m.version('protocore')} from protocore-rust, httpx {httpx.__version__}")
PY
}

# 1. a uv project
p=$work/uv-project
host "$p"
sed -i "s|^dependencies = \[\"protocore\[openai,mcp\]==$version\"\]|dependencies = [\"protocore[openai,mcp]==$version\", \"protocore-rust[openai,mcp]==$version\"]|; s|^test = \[\"protocore\[testing\]==$version\"\]|test = [\"protocore[testing]==$version\", \"protocore-rust[testing]==$version\"]|" "$p/pyproject.toml"
cat >> "$p/pyproject.toml" <<EOF
[tool.uv]
override-dependencies = ["protocore ; sys_platform == 'never'"]
[tool.uv.sources]
protocore-rust = { path = "$vendored" }
EOF
(cd "$p" && uv lock -q --python "$python" && uv sync -q --python "$python" --all-extras \
    && uv sync -q --frozen --all-extras)
verify "uv project" "$p/.venv/bin/python"

# 2. uv pip with an override
p=$work/uv-pip
host "$p/host"
uv venv -q --python "$python" "$p/venv"
echo "protocore ; sys_platform == 'never'" > "$p/overrides.txt"
uv pip install -q --python "$p/venv/bin/python" --override "$p/overrides.txt" "$p/host[test]" \
    "protocore-rust[openai,mcp,testing] @ $vendored"
verify "uv pip" "$p/venv/bin/python"

# 3. pip: the wheel with its extras, then the host
p=$work/pip
host "$p/host"
uv venv -q --seed --python "$python" "$p/venv"
"$p/venv/bin/python" -m pip install -q --disable-pip-version-check "$vendored[openai,mcp,testing]"
"$p/venv/bin/python" -m pip install -q --disable-pip-version-check "$p/host[test]"
verify "pip" "$p/venv/bin/python"
"$p/venv/bin/python" -m pip check --disable-pip-version-check

echo "every recipe of docs/migration.md installed the wheel and passed its check"
