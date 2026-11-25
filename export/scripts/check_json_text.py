#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Check that the shipped code writes no ``serde_json::Value`` through ``Display``.

An integer past 64 bits stands in a document as an object whose key is the
process's own (``crates/protocore/src/json_utils/marker.rs``); a document
written as text must carry the number, so JSON text is written through the
writers of ``json_utils::marker`` only. ``clippy.toml`` denies the writers of
``serde_json`` (``to_string``, ``to_vec``, ``Serializer::with_formatter``,
...), but ``value.to_string()`` and ``format!("{value}")`` reach the same
writer through ``impl Display for Value``, which no clippy entry can deny.

This check builds the library and binary targets of the workspace (what
ships; tests and examples print documents for their own messages) against a
copy of ``serde_json`` without that ``impl``: every such use is then a
compile error, reported with its place. It builds twice, as the wheel is
built (no features: code under ``cfg(not(feature = ...))`` is compiled) and
with ``--all-features`` (the code of every feature). The tree is copied
first, so the check changes no file of the repository (``Cargo.lock``
included) and runs beside the other checks.

What a build on this machine cannot reach is the code under ``cfg`` of
another operating system (``cfg(not(target_os = "linux"))``, ``cfg(windows)``):
no wheel is built for such a target (``scripts/gate_manylinux.sh``: Linux
only), a build for one needs its standard library installed and a C
toolchain for ``aws-lc-sys``, and the check runs offline. The places of such
code are counted instead (``NOT_LINUX``): a new one fails the check until
it is looked at (no ``Value`` written through ``Display``) and counted.

The copies are kept between runs, in ``target/`` (``PROTOCORE_JSON_TEXT_DIR``
moves them), and a file is written only when its content changed, with the
modification time of the change, so cargo rebuilds what changed and nothing
else (``serde_json`` and all that depends on it were built again on every
run). Nothing is fetched: ``cargo`` runs ``--offline`` (``cargo fetch``
and ``cargo deny`` are other steps). ``--clean`` removes the copies.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("PROTOCORE_JSON_TEXT_DIR", REPO_ROOT / "target" / "json-text-check"))
DISPLAY_IMPL = "impl Display for Value {"
# serde_json's own uses of the impl (a raw value read back from a `Value`).
OWN_USE = "raw_value: Some(self.to_string()),"
OWN_REPLACEMENT = "raw_value: Some(crate::to_string(&self).unwrap()),"
PLACE = re.compile(r"^\s*--> (crates/\S+)$", re.M)
#: The two builds: what the wheel is built with, and every feature.
BUILDS = (("no features", []), ("all features", ["--all-features"]))
#: Code under a ``cfg`` that is false on Linux, which no build here compiles: the files and how many places.
NOT_LINUX = {
    "crates/protocore-py/src/bind/dispatch/host_dispatcher/watch.rs": 1,
    "crates/protocore-py/src/log_bridge/levels_watch.rs": 1,
    "crates/protocore-py/src/surface/unbuilt.rs": 1,
    "crates/protocore/src/exec/clock.rs": 1,
}
CFG = re.compile(r"#!?\[cfg(?:_attr)?\((?P<cond>[^\]]*)\)\]")
OTHER_OS = re.compile(r'not\(\s*target_os\s*=\s*"linux"\s*\)|not\(\s*unix\s*\)|\bwindows\b|'
                      r'target_os\s*=\s*"(?:macos|windows|ios|android|freebsd|netbsd|openbsd|wasi|illumos)"|'
                      r'target_family\s*=\s*"(?:windows|wasm)"|target_arch\s*=\s*"wasm')


def serde_json_source() -> Path:
    meta = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--offline"],
        cwd=REPO_ROOT, check=True, capture_output=True, text=True,
    )
    packages = [p for p in json.loads(meta.stdout)["packages"] if p["name"] == "serde_json"]
    if len(packages) != 1:
        raise SystemExit(f"expected one serde_json in the lock, found {len(packages)}")
    return Path(packages[0]["manifest_path"]).parent


def put(path: Path, text: str) -> None:
    """Write ``text`` unless the file has it: a file left alone keeps its modification time, which is what
    tells cargo it did not change."""
    if path.is_file() and path.read_text(encoding="utf-8") == text:
        return
    path.write_text(text, encoding="utf-8")


def without_display(source: Path, into: Path) -> None:
    stamp = into.with_name(into.name + ".source")
    if not into.is_dir() or not stamp.is_file() or stamp.read_text(encoding="utf-8") != str(source):
        shutil.rmtree(into, ignore_errors=True)
        shutil.copytree(source, into)
        stamp.write_text(str(source), encoding="utf-8")
    module = source / "src" / "value" / "mod.rs"
    text = module.read_text(encoding="utf-8")
    start = text.index(DISPLAY_IMPL)
    depth, at = 0, start
    while True:
        if text[at] == "{":
            depth += 1
        elif text[at] == "}":
            depth -= 1
            if depth == 0:
                break
        at += 1
    put(into / "src" / "value" / "mod.rs", text[:start] + text[at + 1:])
    body = (source / "src" / "value" / "de.rs").read_text(encoding="utf-8")
    if OWN_USE not in body:
        raise SystemExit("serde_json's value reader changed: update OWN_USE")
    put(into / "src" / "value" / "de.rs", body.replace(OWN_USE, OWN_REPLACEMENT))


def sync_tree(into: Path) -> None:
    """Make ``into`` the tracked and untracked (not ignored) files of the repository, touching only the files
    whose content differs."""
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        cwd=REPO_ROOT, check=True, capture_output=True,
    ).stdout.decode().split("\0")
    names = set()
    for name in listed:
        source = REPO_ROOT / name
        if not name or not source.is_file():
            continue
        names.add(name)
        target = into / name
        if target.is_file() and not target.is_symlink() and target.read_bytes() == source.read_bytes():
            continue
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.is_symlink() or target.exists():
            target.unlink()
        shutil.copyfile(source, target)
        shutil.copymode(source, target)
    if not into.is_dir():
        return
    for path in sorted(into.rglob("*"), key=lambda p: len(p.parts), reverse=True):
        relative = path.relative_to(into).as_posix()
        if path.is_dir() and not path.is_symlink():
            if not any(path.iterdir()):
                path.rmdir()
        elif relative not in names:
            path.unlink()


def lock_changes(original: str, patched: str) -> list[str]:
    """What the patch changed in the lock of the copy beyond the ``source`` and ``checksum`` of
    ``serde_json``: nothing else may differ, or the check ran against other versions than the build."""
    def packages(text: str) -> list[str]:
        blocks = text.split("\n[[package]]\n")
        out = []
        for block in blocks:
            if re.search(r'^name = "serde_json"$', block, re.M):
                block = "\n".join(line for line in block.split("\n")
                                  if not line.startswith(("source = ", "checksum = ")))
            out.append(block.strip())
        return out
    before, after = packages(original), packages(patched)
    if before == after:
        return []
    return sorted(set(before) ^ set(after))[:4]


def not_linux() -> list[str]:
    found: dict[str, int] = {}
    for file in sorted(REPO_ROOT.glob("crates/*/src/**/*.rs")):
        count = sum(1 for match in CFG.finditer(file.read_text(encoding="utf-8")) if OTHER_OS.search(match["cond"]))
        if count:
            found[file.relative_to(REPO_ROOT).as_posix()] = count
    return [f"{path}: {found.get(path, 0)} place(s) of code under a cfg of another operating system, expected "
            f"{NOT_LINUX.get(path, 0)}: this check cannot compile it; look at it for a serde_json::Value written "
            "through Display, then change NOT_LINUX"
            for path in sorted(set(found) | set(NOT_LINUX)) if found.get(path, 0) != NOT_LINUX.get(path, 0)]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--clean", action="store_true", help="remove the copies and their build")
    args = parser.parse_args()
    if args.clean:
        shutil.rmtree(WORK, ignore_errors=True)
        return 0
    problems = not_linux()
    started = time.monotonic()
    WORK.mkdir(parents=True, exist_ok=True)
    without_display(serde_json_source(), WORK / "serde_json")
    sync_tree(WORK / "tree")
    patch = f'patch.crates-io.serde_json.path="{(WORK / "serde_json").as_posix()}"'
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"))
    for label, features in BUILDS:
        run = subprocess.run(
            ["cargo", "check", "--offline", "--workspace", "--lib", "--bins", *features, "--keep-going",
             "--config", patch],
            cwd=WORK / "tree", env=env, capture_output=True, text=True,
        )
        places = sorted(set(PLACE.findall(run.stderr)))
        if run.returncode != 0:
            problems.extend(f"{place}: a serde_json::Value written through Display ({label}); "
                            "use protocore::json_utils::marker::text (or its writers)" for place in places)
            if not places:
                print(run.stderr[-4000:])
                problems.append(f"the workspace did not build against serde_json without Display ({label})")
    changed = lock_changes((REPO_ROOT / "Cargo.lock").read_text(encoding="utf-8"),
                           (WORK / "tree" / "Cargo.lock").read_text(encoding="utf-8"))
    if changed:
        problems.append("the patch changed more of Cargo.lock than the source of serde_json:\n" + "\n".join(changed))
    for line in problems:
        print(f"FAIL  {line}")
    if problems:
        return 1
    print(f"json text: the shipped code writes no serde_json::Value through Display "
          f"({' and '.join(label for label, _ in BUILDS)}; {time.monotonic() - started:.0f} s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
