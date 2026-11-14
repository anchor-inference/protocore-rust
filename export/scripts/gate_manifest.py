#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""One manifest for the files a build leaves, and the check every consumer runs before it installs one.

    gate_manifest.py write <dir>... --commit <sha>    # manifest.json and SHA256SUMS of each <dir>
    gate_manifest.py verify <dir>... [--commit <sha>] # exit 0: every file is the manifest's; 1: refused

``<dir>`` holds the files of one build (the CI's ``wheels-<arch>`` artifact):
``<kind>/*.whl`` (``release``, ``gate``) and ``sdist/*.tar.gz``, each kind's
directory with the ``build-info.json`` ``scripts/gate_manylinux.sh`` writes
(the image by digest, rustc, cargo, rustup, maturin, auditwheel, uv, the
features). ``write`` puts beside them

* ``manifest.json``: the commit, and per file its kind, architecture,
  features, size and sha256, and the build-info of the build that made it;
* ``SHA256SUMS``: the same digests, in ``sha256sum -c`` form.

``verify`` refuses the directory unless both are there, both name the same
digest for every file, every file has those bytes (a wheel or an sdist the
manifest does not list is refused too), and, with ``--commit``, the manifest
is that commit's. ``run_upstream_tests.py`` (``GATE_WHEELS_FROM``), the
smoke (``scripts/gate_wheel_smoke.sh``) and the release's collect step run
it before they install or copy anything. Standard library only.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

MANIFEST = "manifest.json"
SUMS = "SHA256SUMS"
FORMAT = 1
#: Files a build leaves that the manifest answers for.
PATTERNS = ("*.whl", "*.tar.gz")


class Refused(Exception):
    """The directory is not what its manifest says."""


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _files(folder: Path) -> list[str]:
    return sorted(p.relative_to(folder).as_posix() for pattern in PATTERNS for p in folder.rglob(pattern))


def write(folder: Path, commit: str) -> dict:
    """``manifest.json`` and ``SHA256SUMS`` of the files under ``folder``."""
    files = {}
    for relative in _files(folder):
        path = folder / relative
        info_file = path.parent / "build-info.json"
        try:
            info = json.loads(info_file.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            raise Refused(f"{relative}: no readable build-info.json beside it ({error})") from None
        files[relative] = {"kind": path.parent.name, "arch": info.get("arch"), "features": info.get("features"),
                           "size": path.stat().st_size, "sha256": _sha256(path), "build": info}
    if not files:
        raise Refused(f"{folder}: no wheel and no sdist to answer for")
    manifest = {"format": FORMAT, "commit": commit, "files": files}
    (folder / MANIFEST).write_text(json.dumps(manifest, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    (folder / SUMS).write_text("".join(f"{e['sha256']}  {r}\n" for r, e in files.items()), encoding="utf-8")
    return manifest


def verify(folder: Path, commit: str | None = None) -> dict:
    """The manifest of ``folder`` when every file under it is the manifest's; else :class:`Refused`."""
    try:
        manifest = json.loads((folder / MANIFEST).read_text(encoding="utf-8"))
        sums_text = (folder / SUMS).read_text(encoding="utf-8")
    except (OSError, ValueError) as error:
        raise Refused(f"{folder}: no readable {MANIFEST} and {SUMS} ({error})") from None
    if manifest.get("format") != FORMAT or not isinstance(manifest.get("files"), dict):
        raise Refused(f"{folder}/{MANIFEST}: not a manifest of format {FORMAT}")
    if commit is not None and manifest.get("commit") != commit:
        raise Refused(f"{folder}: built at {manifest.get('commit')}, this tree is {commit}")
    sums = {}
    for line in sums_text.splitlines():
        digest, _, relative = line.partition("  ")
        if len(digest) != 64 or not relative or relative in sums:
            raise Refused(f"{folder}/{SUMS}: a line that is not '<sha256>  <file>' once: {line!r}")
        sums[relative] = digest
    listed = manifest["files"]
    if sums != {r: e.get("sha256") for r, e in listed.items()}:
        raise Refused(f"{folder}: {SUMS} and {MANIFEST} do not name the same files and digests")
    present = _files(folder)
    unlisted = sorted(set(present) - set(listed))
    if unlisted:
        raise Refused(f"{folder}: {unlisted[0]} is not in {MANIFEST}")
    for relative, entry in listed.items():
        path = folder / relative
        if relative not in present or not path.is_file():
            raise Refused(f"{folder}: {relative} of {MANIFEST} is not there")
        actual = _sha256(path)
        if actual != entry["sha256"] or path.stat().st_size != entry.get("size"):
            raise Refused(f"{folder}: {relative} has sha256 {actual}, {MANIFEST} says {entry['sha256']}")
    return manifest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("action", choices=("write", "verify"))
    parser.add_argument("dirs", type=Path, nargs="+", metavar="dir")
    parser.add_argument("--commit", help="the commit the files were built at (write: required)")
    args = parser.parse_args(argv)
    if args.action == "write" and not args.commit:
        parser.error("write needs --commit")
    for folder in args.dirs:
        try:
            manifest = write(folder, args.commit) if args.action == "write" else verify(folder, args.commit)
        except Refused as error:
            print(f"gate_manifest: refused: {error}", file=sys.stderr)
            return 1
        for relative, entry in manifest["files"].items():
            build = entry["build"]
            print(f"{entry['sha256']}  {relative}  ({entry['kind']}, features {entry['features']}, "
                  f"{build.get('image', '?')}, {build.get('rustc', '?')}, {build.get('maturin', '?')})")
        print(f"gate_manifest: {args.action} {folder}: {len(manifest['files'])} files at {manifest['commit']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
