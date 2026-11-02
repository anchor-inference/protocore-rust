#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Write THIRD_PARTY_LICENSES: the license of every crate linked into the wheel.

The extension module links the crates ``protocore-py`` depends on at run
time. Their licenses (MIT, Apache-2.0, Zlib, Unicode-3.0, ...) ask for their
notices to travel with every copy, the binary wheel included, so the wheel
and the sdist carry this file beside LICENSE and NOTICE (``license-files`` in
pyproject.toml).

What counts as linked: the normal dependencies of ``protocore-py``,
transitively, across every target platform — a build for one platform links
a subset. Build dependencies, dev dependencies and procedural macros (and
what only they pull in) run on the build machine and are not in the binary,
so they are left out. Nothing is fetched: ``cargo metadata --offline
--locked`` names the crates from Cargo.lock, and each crate's own license
files are read from the local registry sources. A crate that ships no
license file is listed with the text of the license its expression offers,
from the copy kept in this script, under the crate's authors.

    scripts/gen_third_party_licenses.py --write   # regenerate
    scripts/gen_third_party_licenses.py --check   # fail if the file is stale
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
OUTPUT = REPO_ROOT / "THIRD_PARTY_LICENSES"
ROOT_PACKAGE = "protocore-py"
LICENSE_FILE = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|UNLICENSE|COPYRIGHT)", re.IGNORECASE)

# The license text used for a crate that ships none, when its expression
# offers MIT. Kept here so the generator needs no network.
MIT_TEXT = """\
Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def _metadata() -> dict:
    try:
        out = subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--offline", "--locked"],
            cwd=REPO_ROOT,
            text=True,
        )
    except (OSError, subprocess.CalledProcessError) as exc:
        raise SystemExit(f"cargo metadata failed: {exc}") from exc
    return json.loads(out)


def _linked_packages(metadata: dict) -> list[dict]:
    """Third-party packages the extension module links, sorted by name."""
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    root = next(p["id"] for p in metadata["packages"] if p["name"] == ROOT_PACKAGE)

    def is_proc_macro(package: dict) -> bool:
        return any("proc-macro" in target["kind"] for target in package["targets"])

    seen: set[str] = set()
    stack = [root]
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            normal = any(kind["kind"] is None for kind in dep["dep_kinds"])
            if normal and not is_proc_macro(packages[dep["pkg"]]):
                stack.append(dep["pkg"])
    linked = [packages[i] for i in seen if packages[i]["source"] is not None]
    return sorted(linked, key=lambda p: (p["name"], p["version"]))


def _license_files(package: dict) -> list[tuple[str, str]]:
    """(file name, text) of every license file the crate ships."""
    directory = Path(package["manifest_path"]).parent
    named = []
    if package.get("license_file"):
        named.append(directory / package["license_file"])
    named.extend(
        path
        for path in sorted(directory.iterdir(), key=lambda p: p.name)
        if path.is_file() and LICENSE_FILE.match(path.name)
    )
    files: list[tuple[str, str]] = []
    for path in named:
        if any(name == path.name for name, _ in files):
            continue
        text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
        files.append((path.name, text.rstrip() + "\n"))
    return files


def _fallback(package: dict) -> tuple[str, str]:
    expression = package.get("license") or ""
    if "MIT" not in re.split(r"[\s()]+", expression):
        raise SystemExit(
            f"{package['name']} {package['version']} ships no license file and its "
            f"license ({expression or 'none declared'}) offers no MIT; add its text by hand"
        )
    authors = ", ".join(package.get("authors") or []) or f"the {package['name']} authors"
    return (
        "MIT (the crate ships no license file; its expression offers MIT)",
        f"Copyright (c) {authors}\n\n{MIT_TEXT}",
    )


def render() -> str:
    packages = _linked_packages(_metadata())
    out: list[str] = [
        "Third-party software linked into the protocore-rust extension module",
        "=" * 70,
        "",
        "The native extension (protocore._native) is built from this repository's",
        "own crates, licensed under the MPL-2.0 (LICENSE, NOTICE), and links the",
        "crates below. Each keeps its own license; each license text follows,",
        "as the crate ships it. Where a crate is offered under a choice of",
        "licenses, every text it ships is reproduced.",
        "",
        "Generated by scripts/gen_third_party_licenses.py from Cargo.lock",
        "(every target platform; procedural macros and build-only crates are",
        "not linked and not listed).",
        "",
    ]
    width = max(len(f"{p['name']} {p['version']}") for p in packages)
    for package in packages:
        label = f"{package['name']} {package['version']}"
        out.append(f"  {label:<{width}}  {package.get('license') or 'no license declared'}")
    out.append("")

    printed: dict[str, str] = {}
    for package in packages:
        label = f"{package['name']} {package['version']}"
        out += ["", "-" * 70, label, "-" * 70]
        out.append(f"License: {package.get('license') or 'no license declared'}")
        if package.get("repository"):
            out.append(f"Repository: {package['repository']}")
        files = _license_files(package) or [_fallback(package)]
        for name, text in files:
            digest = hashlib.sha256(text.encode()).hexdigest()
            out.append("")
            if digest in printed:
                out.append(f"{name}: the same text as {printed[digest]} above.")
                continue
            printed[digest] = f"{name} of {label}"
            out.append(f"{name}:")
            out.append("")
            out.append(text.rstrip("\n"))
    return "\n".join(out) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    args = parser.parse_args()
    text = render()
    crates = text.count("\n" + "-" * 70 + "\n") // 2
    if args.write:
        OUTPUT.write_text(text, encoding="utf-8")
        print(f"wrote {OUTPUT.relative_to(REPO_ROOT)} ({crates} crates)")
        return 0
    current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
    if current != text:
        print(
            f"{OUTPUT.relative_to(REPO_ROOT)} is stale: run "
            "scripts/gen_third_party_licenses.py --write",
            file=sys.stderr,
        )
        return 1
    print(f"{OUTPUT.relative_to(REPO_ROOT)} up to date ({crates} crates)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
