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

The extension module is a Rust ``cdylib``, so the part of the Rust standard
library it uses is linked into it as well, with the crates.io crates the
standard library depends on (gimli, addr2line, miniz_oxide, ...). Cargo.lock
does not name them; ``RUST_STD`` below does, for the toolchain pinned in
rust-toolchain.toml, from ``library/Cargo.lock`` of that release, and their
license files are kept beside this script in ``third_party/``. When the
toolchain's sysroot is installed, the list is checked against it: every
standard-library crate built for the target that a program links must be
listed, at the version its debug paths name. A toolchain other than the one
the list was written for is refused until the list is redone.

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

# The standard library linked into the extension, for this toolchain only.
RUST_TOOLCHAIN = "1.98.0"
RUST_STD_FILES = Path(__file__).resolve().parent / "third_party" / f"rust-std-{RUST_TOOLCHAIN}"
RUST_PROJECT = "rust"  # the Rust project's own license files, in RUST_STD_FILES
RUST_LICENSE = "MIT OR Apache-2.0"
# (crate, version, license expression, directory of its license files under
# RUST_STD_FILES). The crates of the Rust project itself carry its files.
RUST_STD: list[tuple[str, str, str, str]] = [
    ("addr2line", "0.25.1", "Apache-2.0 OR MIT", "addr2line-0.25.1"),
    ("adler2", "2.0.1", "0BSD OR MIT OR Apache-2.0", "adler2-2.0.1"),
    ("alloc", RUST_TOOLCHAIN, RUST_LICENSE, RUST_PROJECT),
    ("cfg-if", "1.0.4", "MIT OR Apache-2.0", "cfg-if-1.0.4"),
    # Its own license files, not the project's: they carry the attribution of
    # the libm it includes, derived from musl libc and FreeBSD's msun.
    (
        "compiler_builtins",
        "0.1.160",
        "MIT AND Apache-2.0 WITH LLVM-exception AND (MIT OR Apache-2.0)",
        "compiler_builtins-0.1.160",
    ),
    ("core", RUST_TOOLCHAIN, RUST_LICENSE, RUST_PROJECT),
    ("gimli", "0.32.3", "MIT OR Apache-2.0", "gimli-0.32.3"),
    ("hashbrown", "0.17.1", "MIT OR Apache-2.0", "hashbrown-0.17.1"),
    ("libc", "0.2.185", "MIT OR Apache-2.0", "libc-0.2.185"),
    ("memchr", "2.7.6", "Unlicense OR MIT", "memchr-2.7.6"),
    ("miniz_oxide", "0.8.9", "MIT OR Zlib OR Apache-2.0", "miniz_oxide-0.8.9"),
    ("object", "0.37.3", "Apache-2.0 OR MIT", "object-0.37.3"),
    ("panic_abort", RUST_TOOLCHAIN, RUST_LICENSE, RUST_PROJECT),
    ("panic_unwind", RUST_TOOLCHAIN, RUST_LICENSE, RUST_PROJECT),
    ("rustc-demangle", "0.1.27", "MIT/Apache-2.0", "rustc-demangle-0.1.27"),
    ("rustc-std-workspace-alloc", "1.99.0", RUST_LICENSE, RUST_PROJECT),
    ("rustc-std-workspace-core", "1.99.0", RUST_LICENSE, RUST_PROJECT),
    ("std", RUST_TOOLCHAIN, RUST_LICENSE, RUST_PROJECT),
    ("std_detect", "0.1.5", RUST_LICENSE, RUST_PROJECT),
    ("unwind", RUST_TOOLCHAIN, RUST_LICENSE, RUST_PROJECT),
]
# Standard-library crates the sysroot builds that a program does not link:
# the test harness, procedural-macro support, the profiler runtime.
RUST_SYSROOT_NOT_LINKED = {
    "getopts",
    "proc_macro",
    "profiler_builtins",
    "rustc_literal_escaper",
    "rustc_std_workspace_std",
    "sysroot",
    "test",
}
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


def _rust_std_files(directory: str, license: str) -> list[tuple[str, str]]:
    """(file name, text) of a standard-library crate's license files."""
    root = RUST_STD_FILES / directory
    names = sorted(path.name for path in root.iterdir() if path.is_file())
    if directory == RUST_PROJECT and "LLVM-exception" not in license:
        names = [name for name in names if name != "LLVM-exception.txt"]
    files = []
    for name in names:
        text = (root / name).read_text(encoding="utf-8").replace("\r\n", "\n")
        files.append((name, text.rstrip() + "\n"))
    if not files:
        raise SystemExit(f"no license files in {root}")
    return files


def _check_rust_std() -> None:
    """Refuse a toolchain the list was not written for, or a sysroot it misses."""
    pinned = re.search(
        r'^channel\s*=\s*"([^"]+)"',
        (REPO_ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"),
        re.MULTILINE,
    )
    if not pinned or pinned.group(1) != RUST_TOOLCHAIN:
        raise SystemExit(
            f"rust-toolchain.toml pins {pinned.group(1) if pinned else 'no channel'}, "
            f"the standard-library list is for {RUST_TOOLCHAIN}: redo RUST_STD from "
            "that release's library/Cargo.lock and its crates' license files"
        )
    try:
        sysroot = subprocess.check_output(
            ["rustc", "--print", "sysroot"], cwd=REPO_ROOT, text=True
        ).strip()
        host = subprocess.check_output(
            ["rustc", "--print", "host-tuple"], cwd=REPO_ROOT, text=True
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return  # no toolchain to compare with; the list stands as written
    libdir = Path(sysroot) / "lib" / "rustlib" / host / "lib"
    rlibs = sorted(libdir.glob("lib*.rlib"))
    if not rlibs:
        return
    listed = {name.replace("-", "_"): version for name, version, _, _ in RUST_STD}
    built = {path.name[3:].rsplit("-", 1)[0] for path in rlibs}
    missing = sorted(built - set(listed) - RUST_SYSROOT_NOT_LINKED)
    gone = sorted(set(listed) - built)
    if missing or gone:
        raise SystemExit(
            f"the standard library in {libdir} does not match RUST_STD: "
            f"not listed {missing}, listed but not built {gone}"
        )
    # A debug path names the crate's source directory, `/rust/deps/name-1.2.3/`.
    # The version is read up to the slash that ends the directory, never as a
    # prefix: the bytes after a bare directory name may run on into a hash that
    # starts with digits, and 0.17.15 must not pass for 0.17.1.
    deps = re.compile(rb"/rust/deps/([A-Za-z0-9_-]+?)-(\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?)/")
    for path in rlibs:
        for name, version in set(deps.findall(path.read_bytes())):
            key = name.decode().replace("-", "_")
            if key in listed and version.decode() != listed[key]:
                raise SystemExit(
                    f"{path.name} was built from {name.decode()} {version.decode()}, "
                    f"RUST_STD lists {listed[key]}"
                )


def render() -> str:
    _check_rust_std()
    packages = _linked_packages(_metadata())
    out: list[str] = [
        "Third-party software linked into the protocore-rust extension module",
        "=" * 70,
        "",
        "The native extension (protocore._rs) is built from this repository's",
        "own crates, licensed under the MPL-2.0 (LICENSE, NOTICE), and links the",
        "crates below. Each keeps its own license; each license text follows,",
        "as the crate ships it. Where a crate is offered under a choice of",
        "licenses, every text it ships is reproduced.",
        "",
        "Generated by scripts/gen_third_party_licenses.py from Cargo.lock",
        "(the crates of every target platform; procedural macros and",
        "build-only crates are not linked and not listed). The Rust standard",
        "library, which is linked too, follows the crates; that part is",
        "written for x86_64-unknown-linux-gnu.",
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

    out += [
        "",
        "",
        "Rust standard library",
        "=" * 70,
        "",
        f"The extension module is built with Rust {RUST_TOOLCHAIN} and links, statically,",
        "the part of the Rust standard library it uses and the crates the",
        "standard library depends on, as that release builds them for the",
        f"target (library/Cargo.lock of Rust {RUST_TOOLCHAIN}). The crates of the Rust",
        "project are Copyright (c) The Rust Project Contributors",
        "(https://github.com/rust-lang/rust, COPYRIGHT); compiler_builtins",
        "includes code from LLVM's compiler-rt, under Apache-2.0 WITH",
        "LLVM-exception, and the libm crate, whose math routines derive from",
        "musl libc and FreeBSD's msun (its LICENSE-libm.txt below keeps their",
        "copyright notices).",
        "",
        "This list is the standard library as Rust builds it for",
        "x86_64-unknown-linux-gnu, the only target the wheel is built for; on",
        "another target the standard library links another set of crates.",
        "",
    ]
    width = max(len(f"{name} {version}") for name, version, _, _ in RUST_STD)
    for name, version, license, _ in RUST_STD:
        out.append(f"  {f'{name} {version}':<{width}}  {license}")
    out.append("")
    for name, version, license, directory in RUST_STD:
        label = f"{name} {version}"
        out += ["", "-" * 70, label, "-" * 70]
        out.append(f"License: {license}")
        if directory == RUST_PROJECT or name == "compiler_builtins":
            out.append("Repository: https://github.com/rust-lang/rust")
        for file_name, text in _rust_std_files(directory, license):
            digest = hashlib.sha256(text.encode()).hexdigest()
            out.append("")
            if digest in printed:
                out.append(f"{file_name}: the same text as {printed[digest]} above.")
                continue
            printed[digest] = f"{file_name} of {label}"
            out.append(f"{file_name}:")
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
