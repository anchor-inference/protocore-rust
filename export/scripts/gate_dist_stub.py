#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel is the distribution ``protocore-rust`` and provides the distribution ``protocore``.

A host that depends on ``protocore`` (``protocore==2.0.0a26``,
``protocore[testing]==2.0.0a4``) and reads ``importlib.metadata.version("protocore")``
asks the environment for a distribution of that name. Two things make the
wheel answer:

* **The record of ``protocore``** (``dist-data/purelib/protocore-<version>.dist-info/METADATA``).
  ``importlib.metadata`` finds a distribution by the name of a ``*.dist-info``
  directory in ``sys.path`` and nothing else (``Provides-Dist`` is not read by
  it, by pip or by uv), so the wheel carries a second ``.dist-info``, in its
  ``purelib`` data: the installer unpacks it beside the first, and it is listed
  in the wheel's ``RECORD``, so removing ``protocore-rust`` removes it. It is
  a metadata record only - name, version, requirements and extras of the
  package, no ``RECORD`` of its own - which is deliberate: pip and uv see
  ``protocore`` installed at this version (a requirement ``protocore==<version>``
  is satisfied, a different version is refused with "no RECORD file" instead
  of being unpacked over this package's files). ``maturin`` ships the
  directory as ``[tool.maturin] data = "dist-data"``; ``write`` makes it from
  ``pyproject.toml`` and ``--check`` finds it out of date, so a new version
  or a new requirement cannot reach a wheel without it.
* **``Provides-Dist: protocore``** in the wheel's own ``METADATA``. maturin
  has no field that writes it, so ``finish`` adds the line to a finished wheel
  (and its ``RECORD`` entry), and ``verify`` finds a wheel without it. The line
  is for tools that read the metadata of a wheel before installing it; no
  resolver acts on it, which is why the record above exists.

    gate_dist_stub.py write            # (re)make dist-data/ from pyproject.toml
    gate_dist_stub.py --check          # dist-data/ is what pyproject.toml says
    gate_dist_stub.py finish <wheel>   # add Provides-Dist to the wheel's METADATA
    gate_dist_stub.py verify <wheel>   # the wheel has both, and its RECORD is exact
"""
from __future__ import annotations

import argparse
import base64
import csv
import hashlib
import io
import os
import re
import shutil
import sys
import tempfile
import tomllib
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
DATA_DIR = REPO_ROOT / "dist-data"
PROVIDED = "protocore"
PROVIDES_LINE = f"Provides-Dist: {PROVIDED}"


def _normalized(name: str) -> str:
    return re.sub(r"[-_.]+", "_", name).lower()


def _pyproject() -> dict:
    return tomllib.loads((REPO_ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]


def stub_metadata(project: dict | None = None) -> str:
    """The ``METADATA`` of the record of ``protocore``: the package's requirements and extras, under its name."""
    project = project or _pyproject()
    lines = ["Metadata-Version: 2.1", f"Name: {PROVIDED}", f"Version: {project['version']}",
             f"Summary: {project['description']}", f"Requires-Python: {project['requires-python']}"]
    lines += [f"Requires-Dist: {requirement}" for requirement in project.get("dependencies", [])]
    for extra, requirements in project.get("optional-dependencies", {}).items():
        lines.append(f"Provides-Extra: {extra}")
        lines += [f"Requires-Dist: {requirement} ; extra == '{extra}'" for requirement in requirements]
    body = (f"This directory is the record of the distribution `{PROVIDED}`, installed with the wheel of "
            f"`{project['name']}` (the Rust translation of {PROVIDED}, which provides the import package "
            f"`{PROVIDED}`). It makes `importlib.metadata.version('{PROVIDED}')` answer and a requirement "
            f"`{PROVIDED}==<this version>` hold. It has no RECORD: uninstall `{project['name']}` to remove it.")
    return "\n".join(lines) + "\n\n" + body + "\n"


def stub_dir(project: dict | None = None) -> Path:
    project = project or _pyproject()
    return DATA_DIR / "purelib" / f"{PROVIDED}-{project['version']}.dist-info"


def write() -> None:
    shutil.rmtree(DATA_DIR, ignore_errors=True)
    target = stub_dir()
    target.mkdir(parents=True)
    (target / "METADATA").write_text(stub_metadata(), encoding="utf-8")
    print(f"wrote {target.relative_to(REPO_ROOT)}")


def check() -> list[str]:
    """What is wrong with ``dist-data/``: it is exactly the one record ``write`` makes."""
    project = _pyproject()
    expected = stub_dir(project) / "METADATA"
    found = sorted(p.relative_to(REPO_ROOT).as_posix() for p in DATA_DIR.rglob("*") if p.is_file())
    problems = []
    if found != [expected.relative_to(REPO_ROOT).as_posix()]:
        problems.append(f"dist-data holds {found}, expected only {expected.relative_to(REPO_ROOT).as_posix()}")
    elif expected.read_text(encoding="utf-8") != stub_metadata(project):
        problems.append(f"{expected.relative_to(REPO_ROOT).as_posix()} is out of date with pyproject.toml "
                        "(export/scripts/gate_dist_stub.py write)")
    maturin = tomllib.loads((REPO_ROOT / "pyproject.toml").read_text(encoding="utf-8")).get("tool", {}).get("maturin", {})
    if maturin.get("data") != "dist-data":
        problems.append('pyproject.toml: [tool.maturin] does not ship `data = "dist-data"`')
    # `data` is not in an sdist unless named: a wheel built from the archive would lack the record.
    if not any(item.get("format") == "sdist" and str(item.get("path", "")).startswith("dist-data")
               for item in maturin.get("include", [])):
        problems.append('pyproject.toml: [tool.maturin] include does not put dist-data/ into the sdist')
    return problems


def _record_line(name: str, data: bytes) -> list[str]:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return [name, f"sha256={digest}", str(len(data))]


def _dist_info(archive: zipfile.ZipFile) -> str:
    names = {n.split("/", 1)[0] for n in archive.namelist() if n.split("/", 1)[0].endswith(".dist-info")}
    if len(names) != 1:
        raise SystemExit(f"the wheel has {len(names)} top-level .dist-info directories ({sorted(names)})")
    return names.pop()


def finish(wheel: Path) -> bool:
    """Add ``Provides-Dist`` to the wheel's ``METADATA`` and ``RECORD``; False when it was there."""
    with zipfile.ZipFile(wheel) as source:
        info = _dist_info(source)
        metadata_name, record_name = f"{info}/METADATA", f"{info}/RECORD"
        metadata = source.read(metadata_name).decode("utf-8")
        if PROVIDES_LINE in metadata.splitlines():
            return False
        head, separator, body = metadata.partition("\n\n")
        patched = (head + "\n" + PROVIDES_LINE + separator + body).encode("utf-8")
        rows = [row for row in csv.reader(io.StringIO(source.read(record_name).decode("utf-8")))]
        out = io.StringIO()
        writer = csv.writer(out, lineterminator="\n")
        for row in rows:
            writer.writerow(_record_line(metadata_name, patched) if row and row[0] == metadata_name else row)
        handle, tmp_name = tempfile.mkstemp(suffix=".whl", dir=wheel.parent)
        os.close(handle)
        with zipfile.ZipFile(tmp_name, "w") as target:
            for item in source.infolist():
                data = source.read(item.filename)
                if item.filename == metadata_name:
                    data = patched
                elif item.filename == record_name:
                    data = out.getvalue().encode("utf-8")
                copy = zipfile.ZipInfo(item.filename, item.date_time)
                copy.compress_type, copy.external_attr = item.compress_type, item.external_attr
                copy.create_system = item.create_system
                target.writestr(copy, data)
    os.replace(tmp_name, wheel)
    return True


def verify(wheel: Path) -> list[str]:
    """What is wrong with the wheel: no ``Provides-Dist``, no record of ``protocore``, a ``RECORD`` that is not exact."""
    problems = []
    with zipfile.ZipFile(wheel) as archive:
        info = _dist_info(archive)
        metadata = archive.read(f"{info}/METADATA").decode("utf-8")
        headers = metadata.partition("\n\n")[0].splitlines()
        fields = dict(line.split(": ", 1) for line in headers if ": " in line)
        name, version = fields.get("Name", ""), fields.get("Version", "")
        if PROVIDES_LINE not in headers:
            problems.append(f"METADATA has no `{PROVIDES_LINE}` (export/scripts/gate_dist_stub.py finish)")
        stub = f"{_normalized(name)}-{version}.data/purelib/{PROVIDED}-{version}.dist-info/METADATA"
        if stub not in archive.namelist():
            problems.append(f"the wheel has no {stub}")
        else:
            text = archive.read(stub).decode("utf-8")
            expected = {f"Name: {PROVIDED}", f"Version: {version}", "Provides-Extra: testing"}
            missing = sorted(expected - set(text.splitlines()))
            if missing:
                problems.append(f"{stub} lacks {missing}")
            if any(n.endswith(f"{PROVIDED}-{version}.dist-info/RECORD") for n in archive.namelist()):
                problems.append("the record of protocore has a RECORD of its own (it must have none)")
        record = {row[0]: row for row in csv.reader(io.StringIO(archive.read(f"{info}/RECORD").decode("utf-8")))
                  if row}
        for item in archive.infolist():
            if item.is_dir() or item.filename == f"{info}/RECORD":
                continue
            row = record.get(item.filename)
            if row is None:
                problems.append(f"RECORD has no entry for {item.filename}")
            elif row[1:] != _record_line(item.filename, archive.read(item.filename))[1:]:
                problems.append(f"RECORD is wrong for {item.filename}")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="dist-data/ is what pyproject.toml says")
    parser.add_argument("command", nargs="?", choices=["write", "finish", "verify"])
    parser.add_argument("wheel", nargs="?", type=Path)
    args = parser.parse_args()
    if args.check:
        problems = check()
        for line in problems:
            print(f"FAIL  {line}")
        if not problems:
            print(f"dist-data: the record of {PROVIDED} {_pyproject()['version']} is what pyproject.toml says")
        return 1 if problems else 0
    if args.command == "write":
        write()
        return 0
    if args.command in ("finish", "verify") and (args.wheel is None or not args.wheel.is_file()):
        parser.error(f"{args.command} needs a wheel file")
    if args.command == "finish":
        print(f"{args.wheel.name}: {'added' if finish(args.wheel) else 'already has'} `{PROVIDES_LINE}`")
        problems = verify(args.wheel)
    elif args.command == "verify":
        problems = verify(args.wheel)
    else:
        parser.error("a command or --check")
    for line in problems:
        print(f"FAIL  {line}")
    if not problems:
        print(f"{args.wheel.name}: Provides-Dist, the record of {PROVIDED}, an exact RECORD")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
