# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The wheel is the distribution ``protocore-rust`` and also answers as ``protocore``.

A host asks the environment for the distribution ``protocore``
(``importlib.metadata.version("protocore")``, a requirement ``protocore==X``,
``protocore[testing]``); the wheel carries a record of that distribution and
``Provides-Dist: protocore`` (``export/scripts/gate_dist_stub.py``). The first
group runs on the wheel installed in this interpreter's environment, the
second on a wheel made by hand, so each way the metadata can go wrong is found.
"""
from __future__ import annotations

import base64
import csv
import hashlib
import io
import shutil
import sys
import zipfile
from importlib import metadata
from pathlib import Path

import pytest

import protocore

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

import gate_dist_stub  # noqa: E402

PYPROJECT = gate_dist_stub._pyproject()


def test_the_distribution_protocore_is_installed_with_the_wheel() -> None:
    assert metadata.version("protocore") == protocore.__version__ == PYPROJECT["version"]


def test_the_wheel_provides_protocore_and_is_found_by_its_own_name() -> None:
    own = metadata.metadata("protocore-rust")
    assert own.get_all("Provides-Dist") == ["protocore"]
    assert own["Version"] == protocore.__version__


def test_the_distribution_protocore_has_the_extras_and_requirements_of_the_pin() -> None:
    record = metadata.metadata("protocore")
    assert {"testing", "openai", "mcp"} <= set(record.get_all("Provides-Extra") or [])
    requires = metadata.requires("protocore") or []
    assert "pytest>=8.2 ; extra == 'testing'" in requires
    assert "pytest-asyncio>=0.23 ; extra == 'testing'" in requires
    # What the package needs to run is the same under both names.
    own = {r for r in metadata.requires("protocore-rust") or [] if "extra ==" not in r}
    assert own == {r for r in requires if "extra ==" not in r}


def test_the_record_of_protocore_has_no_files_to_remove_on_its_own() -> None:
    distribution = metadata.distribution("protocore")
    assert distribution.files is None, "the record of protocore lists files: a second uninstall would break"
    # ... and it is taken out with the wheel: protocore-rust's RECORD lists it.
    listed = {str(f) for f in metadata.files("protocore-rust") or []}
    assert f"protocore-{PYPROJECT['version']}.dist-info/METADATA" in listed


def test_the_stub_in_the_tree_is_what_pyproject_says() -> None:
    assert gate_dist_stub.check() == []


# ---- a wheel made by hand ------------------------------------------------------------------------------------------


def _record_row(name: str, data: bytes) -> list[str]:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return [name, f"sha256={digest}", str(len(data))]


def _wheel(tmp_path: Path, provides: bool, stub: bool, version: str = "1.2.3") -> Path:
    files = {
        "pkg_rust-%s.dist-info/METADATA" % version: ("Metadata-Version: 2.4\nName: pkg-rust\nVersion: %s\n%s\n"
                                                      % (version, "Provides-Dist: protocore\n" if provides else "")).encode(),
        "pkg_rust-%s.dist-info/WHEEL" % version: b"Wheel-Version: 1.0\n",
        "pkg/__init__.py": b"",
    }
    if stub:
        files[f"pkg_rust-{version}.data/purelib/protocore-{version}.dist-info/METADATA"] = (
            f"Metadata-Version: 2.1\nName: protocore\nVersion: {version}\nProvides-Extra: testing\n").encode()
    out = io.StringIO()
    writer = csv.writer(out, lineterminator="\n")
    for name, data in files.items():
        writer.writerow(_record_row(name, data))
    record = f"pkg_rust-{version}.dist-info/RECORD"
    writer.writerow([record, "", ""])
    path = tmp_path / f"pkg_rust-{version}-py3-none-any.whl"
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in files.items():
            archive.writestr(name, data)
        archive.writestr(record, out.getvalue())
    return path


def test_a_wheel_without_provides_dist_is_refused_and_finish_repairs_it(tmp_path: Path) -> None:
    wheel = _wheel(tmp_path, provides=False, stub=True)
    assert any("Provides-Dist" in p for p in gate_dist_stub.verify(wheel))
    assert gate_dist_stub.finish(wheel) is True
    assert gate_dist_stub.verify(wheel) == []
    with zipfile.ZipFile(wheel) as archive:
        assert "Provides-Dist: protocore" in archive.read("pkg_rust-1.2.3.dist-info/METADATA").decode().splitlines()
    assert gate_dist_stub.finish(wheel) is False, "a second finish must change nothing"


def test_a_wheel_without_the_record_of_protocore_is_refused(tmp_path: Path) -> None:
    wheel = _wheel(tmp_path, provides=True, stub=False)
    assert any("no pkg_rust-1.2.3.data/purelib/protocore-1.2.3.dist-info/METADATA" in p
               for p in gate_dist_stub.verify(wheel))


def test_a_record_of_another_version_is_refused(tmp_path: Path) -> None:
    wheel = _wheel(tmp_path, provides=True, stub=True)
    stale = tmp_path / "stale.whl"
    with zipfile.ZipFile(wheel) as source, zipfile.ZipFile(stale, "w") as target:
        for item in source.infolist():
            target.writestr(item, source.read(item.filename).replace(b"Version: 1.2.3\nProvides-Extra",
                                                                     b"Version: 9.9.9\nProvides-Extra"))
    problems = gate_dist_stub.verify(stale)
    assert any("lacks" in p or "RECORD is wrong" in p for p in problems), problems


def test_a_record_that_does_not_match_the_files_is_refused(tmp_path: Path) -> None:
    wheel = _wheel(tmp_path, provides=True, stub=True)
    broken = tmp_path / "broken.whl"
    with zipfile.ZipFile(wheel) as source, zipfile.ZipFile(broken, "w") as target:
        for item in source.infolist():
            data = source.read(item.filename)
            target.writestr(item, data + b"# changed\n" if item.filename == "pkg/__init__.py" else data)
    assert any("RECORD is wrong for pkg/__init__.py" in p for p in gate_dist_stub.verify(broken))


def test_a_stub_of_the_tree_that_drifted_from_pyproject_is_found(tmp_path: Path, monkeypatch) -> None:
    shutil.copytree(ROOT / "dist-data", tmp_path / "dist-data")
    (tmp_path / "pyproject.toml").write_text((ROOT / "pyproject.toml").read_text(encoding="utf-8"), encoding="utf-8")
    monkeypatch.setattr(gate_dist_stub, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(gate_dist_stub, "DATA_DIR", tmp_path / "dist-data")
    assert gate_dist_stub.check() == []
    # A requirement added to pyproject.toml and not to the record.
    text = (tmp_path / "pyproject.toml").read_text(encoding="utf-8").replace(
        'testing = ["pytest>=8.2", "pytest-asyncio>=0.23"]', 'testing = ["pytest>=8.2", "pytest-asyncio>=0.23", "anyio"]')
    (tmp_path / "pyproject.toml").write_text(text, encoding="utf-8")
    assert any("out of date" in p for p in gate_dist_stub.check())


def test_the_sdist_carries_the_record_too(tmp_path: Path, monkeypatch) -> None:
    """``data`` is left out of an sdist unless ``include`` names it: a wheel built from the archive would not answer."""
    shutil.copytree(ROOT / "dist-data", tmp_path / "dist-data")
    text = (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    assert '{ path = "dist-data/**/*", format = "sdist" }' in text
    (tmp_path / "pyproject.toml").write_text(text.replace('{ path = "dist-data/**/*", format = "sdist" },', ""),
                                             encoding="utf-8")
    monkeypatch.setattr(gate_dist_stub, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(gate_dist_stub, "DATA_DIR", tmp_path / "dist-data")
    assert any("into the sdist" in p for p in gate_dist_stub.check())


@pytest.mark.parametrize("extra", ["testing", "openai", "mcp", "dev"])
def test_every_extra_of_the_project_is_in_the_record(extra: str) -> None:
    assert extra in PYPROJECT["optional-dependencies"]
    assert f"Provides-Extra: {extra}" in gate_dist_stub.stub_metadata().splitlines()
