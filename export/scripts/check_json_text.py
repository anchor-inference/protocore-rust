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
compile error, reported with its place. The tree is copied first, so the
check changes no file of the repository (``Cargo.lock`` included) and runs
beside the other checks.

``--keep`` leaves the copy and its target directory for a look.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
WORK = Path(os.environ.get("PROTOCORE_JSON_TEXT_DIR", REPO_ROOT / "target" / "json-text-check"))
DISPLAY_IMPL = "impl Display for Value {"
# serde_json's own uses of the impl (a raw value read back from a `Value`).
OWN_USE = "raw_value: Some(self.to_string()),"
OWN_REPLACEMENT = "raw_value: Some(crate::to_string(&self).unwrap()),"
PLACE = re.compile(r"^\s*--> (crates/\S+)$", re.M)


def serde_json_source() -> Path:
    meta = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked"],
        cwd=REPO_ROOT, check=True, capture_output=True, text=True,
    )
    packages = [p for p in json.loads(meta.stdout)["packages"] if p["name"] == "serde_json"]
    if len(packages) != 1:
        raise SystemExit(f"expected one serde_json in the lock, found {len(packages)}")
    return Path(packages[0]["manifest_path"]).parent


def without_display(source: Path, into: Path) -> None:
    shutil.copytree(source, into)
    module = into / "src" / "value" / "mod.rs"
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
    module.write_text(text[:start] + text[at + 1:], encoding="utf-8")
    reader = into / "src" / "value" / "de.rs"
    body = reader.read_text(encoding="utf-8")
    if OWN_USE not in body:
        raise SystemExit("serde_json's value reader changed: update OWN_USE")
    reader.write_text(body.replace(OWN_USE, OWN_REPLACEMENT), encoding="utf-8")


def copy_tree(into: Path) -> None:
    listed = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        cwd=REPO_ROOT, check=True, capture_output=True,
    ).stdout.decode().split("\0")
    for name in listed:
        if not name:
            continue
        source = REPO_ROOT / name
        if not source.is_file():
            continue
        target = into / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    shutil.rmtree(WORK / "tree", ignore_errors=True)
    shutil.rmtree(WORK / "serde_json", ignore_errors=True)
    WORK.mkdir(parents=True, exist_ok=True)
    without_display(serde_json_source(), WORK / "serde_json")
    copy_tree(WORK / "tree")
    patch = f'patch.crates-io.serde_json.path="{(WORK / "serde_json").as_posix()}"'
    env = dict(os.environ, CARGO_TARGET_DIR=str(WORK / "target"))
    run = subprocess.run(
        ["cargo", "check", "--workspace", "--lib", "--bins", "--all-features",
         "--keep-going", "--config", patch],
        cwd=WORK / "tree", env=env, capture_output=True, text=True,
    )
    places = sorted(set(PLACE.findall(run.stderr)))
    if not args.keep:
        shutil.rmtree(WORK / "tree", ignore_errors=True)
        shutil.rmtree(WORK / "serde_json", ignore_errors=True)
    if run.returncode != 0:
        for place in places:
            print(f"FAIL  {place}: a serde_json::Value written through Display; "
                  "use protocore::json_utils::marker::text (or its writers)")
        if not places:
            print(run.stderr[-4000:])
            print("FAIL  the workspace did not build against serde_json without Display")
        return 1
    print("json text: the shipped code writes no serde_json::Value through Display")
    return 0


if __name__ == "__main__":
    sys.exit(main())
