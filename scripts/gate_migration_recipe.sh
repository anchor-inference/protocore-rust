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
# project (the toml block merged into the host's pyproject.toml, then the
# document's `uv lock && uv sync ...` and the same with --frozen), uv pip with
# an override (the first bash block), and pip in two commands (the second) -
# is taken from docs/migration.md itself and must install the wheel and no
# PyPI file of protocore, keep the extras' requirements (httpx, pytest),
# import the host, and pass the check that closes the section. Needs uv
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

# The recipes and the check of section 5, as the document writes them: the
# toml block of the uv project and the inline `uv lock && uv sync ...` after it,
# the two bash blocks (uv pip; pip), and the python check that closes the
# section. The wheel's path and version in them are replaced by this wheel's;
# `uv pip compile` (which needs the host's requirements.in) is the one line
# not run. Nothing of a recipe is written here, so a change of the document is
# what runs.
check=$work/check.py
python3 - "$work" "$version" "$(basename "$wheel")" <<'PY'
import pathlib, re, sys
work, version, wheel = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
text = open("docs/migration.md", encoding="utf-8").read()
start = text.index("## 5. ")
section = text[start:text.index("\n## 6. ", start)]
python = re.findall(r"```python\n(.*?)```", section, re.S)
toml = re.findall(r"```toml\n(.*?)```", section, re.S)
bash = re.findall(r"```bash\n(.*?)```", section, re.S)
sync = re.search(r"`(uv lock && uv sync[^`]*)`", section)
if not python or len(toml) != 1 or len(bash) != 2 or sync is None:
    raise SystemExit("docs/migration.md section 5: expected a toml block, `uv lock && uv sync ...`, "
                     "two bash blocks and a python check")
said = re.search(r"protocore-rust\[[a-z,]+\]==([0-9A-Za-z.]+)", section)
if said is None:
    raise SystemExit("docs/migration.md section 5 names no version of protocore-rust")
def ours(code):
    code = re.sub(r"vendor/protocore_rust-[^\s\"\]]*?\.whl", "vendor/" + wheel, code)
    return code.replace(said.group(1), version)
(work / "check.py").write_text(python[-1], encoding="utf-8")
(work / "project.toml").write_text(ours(toml[0]), encoding="utf-8")
(work / "project.sh").write_text(ours(sync.group(1)) + "\n", encoding="utf-8")
uv_pip = [line for line in ours(bash[0]).splitlines() if not line.startswith("uv pip compile")]
(work / "uv-pip.sh").write_text("\n".join(uv_pip) + "\n", encoding="utf-8")
pip = [re.sub(r"^pip ", '"$PYTHON" -m pip ', line) for line in ours(bash[1]).splitlines()]
(work / "pip.sh").write_text("\n".join(pip) + "\n", encoding="utf-8")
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

vendor() { mkdir -p "$1/vendor" && cp "$vendored" "$1/vendor/"; }

# 1. a uv project: the host's pyproject.toml with the document's block merged
#    in (its dependencies next to the host's, its [tool.uv] tables as they are).
p=$work/uv-project
host "$p"
vendor "$p"
python3 - "$p/pyproject.toml" "$work/project.toml" <<'PY'
import json, sys, tomllib
host_path, block_path = sys.argv[1:]
host = tomllib.loads(open(host_path).read())
block_text = open(block_path).read()
block = tomllib.loads(block_text)
deps = host["project"]["dependencies"] + block["project"].get("dependencies", [])
optional = dict(host["project"].get("optional-dependencies", {}))
for name, extra in block["project"].get("optional-dependencies", {}).items():
    optional[name] = optional.get(name, []) + extra
tool = block_text[block_text.index("[tool.uv]"):]
lines = ["[project]", 'name = "host-app"', 'version = "0.1.0"', 'requires-python = ">=3.12"',
         f"dependencies = {json.dumps(deps)}", "[project.optional-dependencies]"]
lines += [f"{name} = {json.dumps(extra)}" for name, extra in optional.items()]
lines += ["[build-system]", 'requires = ["hatchling"]', 'build-backend = "hatchling.build"',
          "[tool.hatch.build.targets.wheel]", 'packages = ["host_app"]', tool]
open(host_path, "w").write("\n".join(lines) + "\n")
PY
(cd "$p" && UV_PYTHON=$python bash -euo pipefail "$work/project.sh")
# The lock it wrote installs the same with nothing resolved again.
(cd "$p" && UV_PYTHON=$python bash -euo pipefail -c "$(sed 's/uv sync/uv sync --frozen/' "$work/project.sh" | sed 's/^uv lock && //')")
verify "uv project" "$p/.venv/bin/python"

# 2. uv pip, the first bash block, in a fresh virtual environment.
p=$work/uv-pip
host "$p/host"
vendor "$p"
uv venv -q --python "$python" "$p/venv"
(cd "$p" && VIRTUAL_ENV=$p/venv bash -euo pipefail "$work/uv-pip.sh")
verify "uv pip" "$p/venv/bin/python"

# 3. pip, the second bash block: the wheel with its extras, then the host.
p=$work/pip
host "$p/host"
vendor "$p"
uv venv -q --seed --python "$python" "$p/venv"
(cd "$p" && PYTHON=$p/venv/bin/python PIP_DISABLE_PIP_VERSION_CHECK=1 bash -euo pipefail "$work/pip.sh")
verify "pip" "$p/venv/bin/python"
"$p/venv/bin/python" -m pip check --disable-pip-version-check

echo "every recipe of docs/migration.md installed the wheel and passed its check"
