# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The constants-reader substitute counts a read in a module the wheel ships as the pin's Python."""
from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


def _load():
    sys.path.insert(0, str(ROOT / "export" / "scripts"))
    source = ROOT / "export" / "scripts" / "check_source_shape.py"
    spec = importlib.util.spec_from_file_location("_gate_check_source_shape", source)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_the_pin_python_files_are_the_listed_modules(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    shape = _load()
    fragments = tmp_path / "native.d"
    fragments.mkdir()
    (fragments / "a.toml").write_text('area = "a"\npin_python_modules = ["protocore.x.mod", "protocore.pkg"]\n')
    (fragments / "b.toml").write_text('area = "b"\nnames = []\n')
    facade = tmp_path / "python"
    (facade / "protocore" / "x").mkdir(parents=True)
    (facade / "protocore" / "x" / "mod.py").write_text("rc.some_field\n")
    (facade / "protocore" / "pkg").mkdir()
    (facade / "protocore" / "pkg" / "__init__.py").write_text("")
    monkeypatch.setattr(shape, "NATIVE_FRAGMENTS", fragments)
    monkeypatch.setattr(shape, "FACADE", facade)
    assert shape._pin_python_files() == [facade / "protocore" / "x" / "mod.py",
                                         facade / "protocore" / "pkg" / "__init__.py"]


def test_session_memory_is_scanned_for_readers() -> None:
    shape = _load()
    files = shape._pin_python_files()
    assert ROOT / "python" / "protocore" / "runtime" / "context" / "session_memory.py" in files
    text = files[[f.name for f in files].index("session_memory.py")].read_text(encoding="utf-8")
    assert any(m.group(1) == "session_memory_running_summary_token_cap" for m in shape.RC_READ.finditer(text))
