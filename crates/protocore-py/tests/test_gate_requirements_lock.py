# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``export/gate/requirements.lock`` is made by ``export/scripts/gen_requirements_lock.py`` from
``requirements.base.lock`` and ``requirements.variants.toml``, and the gate checks that it is.

The variants are the packages another version replaces on CPython 3.15 (pydantic and its core,
markupsafe, PyYAML): they were added to the lock by hand, with a script that stayed in a log, and
the next ``uv export`` would have taken them away without a word.
"""
from __future__ import annotations

import re
import shutil
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "export" / "scripts"))

import gen_requirements_lock as gen  # noqa: E402


def _copy(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path, Path]:
    """The three files in a directory of the test's own, which the generator then reads."""
    paths = []
    for name in ("requirements.lock", "requirements.base.lock", "requirements.variants.toml"):
        target = tmp_path / name
        shutil.copy(ROOT / "export" / "gate" / name, target)
        paths.append(target)
    monkeypatch.setattr(gen, "LOCK", paths[0])
    monkeypatch.setattr(gen, "BASE", paths[1])
    monkeypatch.setattr(gen, "VARIANTS", paths[2])
    return paths[0], paths[1], paths[2]


def test_the_lock_is_what_its_inputs_make() -> None:
    assert gen.check() == 0
    assert gen.make() == (ROOT / "export" / "gate" / "requirements.lock").read_text(encoding="utf-8")


def test_the_lock_has_both_entries_of_each_variant_under_a_marker() -> None:
    lock = (ROOT / "export" / "gate" / "requirements.lock").read_text(encoding="utf-8")
    spec = tomllib.loads((ROOT / "export" / "gate" / "requirements.variants.toml").read_text(encoding="utf-8"))
    assert {v["name"] for v in spec["variant"]} == {"pydantic", "pydantic-core", "markupsafe", "pyyaml"}
    for variant in spec["variant"]:
        name = re.escape(variant["name"])
        assert re.search(rf"(?m)^{name}=={re.escape(variant['base'])} ; python_full_version < '3\.15' \\$", lock)
        assert re.search(rf"(?m)^{name}=={re.escape(variant['version'])} ; python_full_version >= '3\.15' \\$", lock)
        for digest in variant["hashes"]:
            assert f"--hash=sha256:{digest}" in lock
    base = (ROOT / "export" / "gate" / "requirements.base.lock").read_text(encoding="utf-8")
    assert "python_full_version" not in base


def test_a_lock_edited_by_hand_is_not_the_one_the_inputs_make(tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
                                                              capsys: pytest.CaptureFixture) -> None:
    lock, _, _ = _copy(tmp_path, monkeypatch)
    text = lock.read_text(encoding="utf-8")
    assert gen.check() == 0
    lock.write_text(text.replace("pydantic==2.14.4 ; python_full_version >= '3.15'",
                                 "pydantic==2.14.3 ; python_full_version >= '3.15'", 1), encoding="utf-8")
    assert gen.check() == 1 and "not what requirements.base.lock" in capsys.readouterr().out
    # Written again, it is the inputs'.
    gen.LOCK.write_text(gen.make(), encoding="utf-8")
    assert gen.check() == 0


def test_a_variant_whose_hashes_are_changed_makes_another_lock(tmp_path: Path,
                                                               monkeypatch: pytest.MonkeyPatch) -> None:
    _, _, variants = _copy(tmp_path, monkeypatch)
    spec = variants.read_text(encoding="utf-8")
    first = re.search(r'    "([0-9a-f]{64})",\n', spec)[1]
    variants.write_text(spec.replace(first, "0" * 64, 1), encoding="utf-8")
    assert gen.check() == 1


def test_a_new_export_that_moves_a_variants_base_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _, base, _ = _copy(tmp_path, monkeypatch)
    base.write_text(base.read_text(encoding="utf-8").replace("pydantic==2.13.4", "pydantic==2.13.5", 1),
                    encoding="utf-8")
    with pytest.raises(SystemExit, match="variant pydantic: the base lock has 2.13.5"):
        gen.make()


def test_a_marker_in_the_base_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _, base, _ = _copy(tmp_path, monkeypatch)
    base.write_text(base.read_text(encoding="utf-8").replace(
        "anyio==4.16.0 \\", "anyio==4.16.0 ; python_full_version < '3.15' \\", 1), encoding="utf-8")
    with pytest.raises(SystemExit, match="not the lock"):
        gen.make()


def test_a_variant_its_requirements_cannot_be_installed_with_is_refused(tmp_path: Path,
                                                                        monkeypatch: pytest.MonkeyPatch) -> None:
    # pydantic 2.14.4 pins pydantic-core 2.50.5: a core variant of another version is not a lock.
    _, _, variants = _copy(tmp_path, monkeypatch)
    spec = variants.read_text(encoding="utf-8")
    variants.write_text(spec.replace('name = "pydantic-core"\nbase = "2.46.4"\nversion = "2.50.5"',
                                     'name = "pydantic-core"\nbase = "2.46.4"\nversion = "2.50.4"', 1), encoding="utf-8")
    with pytest.raises(SystemExit, match=r"pydantic==2.14.4 requires pydantic-core==2.50.5, and from 3.15 the lock "
                                         r"holds pydantic-core==2.50.4"):
        gen.make()
    # Without the core's variant the newest interpreters would take the base's core.
    variants.write_text(spec.replace('requires = { "pydantic-core" = "2.50.5" }',
                                     'requires = { "pydantic-core" = "2.46.4" }', 1), encoding="utf-8")
    with pytest.raises(SystemExit, match="holds pydantic-core==2.50.5"):
        gen.make()


def test_a_variant_that_states_no_requirements_is_refused(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _, _, variants = _copy(tmp_path, monkeypatch)
    spec = variants.read_text(encoding="utf-8")
    variants.write_text(spec.replace('requires = { "pydantic-core" = "2.50.5" }\n', "", 1), encoding="utf-8")
    with pytest.raises(SystemExit, match="variant pydantic: no `requires`"):
        gen.make()


def test_the_requirements_of_a_release_are_its_exact_pins_of_the_lock() -> None:
    release = {"info": {"requires_dist": [
        "annotated-types>=0.6.0", "pydantic_core==2.50.5", "typing-extensions>=4.14.1",
        "email-validator>=2.0.0; extra == 'email'", "tzdata==2025.1 ; python_version >= '3.9' and extra == 'timezone'",
        "not-in-the-lock==1.0",
    ]}}
    assert gen.exact_pins(release, {"pydantic-core", "tzdata", "annotated-types"}) == {"pydantic-core": "2.50.5"}
    assert gen.exact_pins({"info": {"requires_dist": None}}, {"x"}) == {}


def test_the_gate_runs_the_check() -> None:
    area = tomllib.loads((ROOT / "export" / "gate" / "gate.d" / "integration.toml").read_text(encoding="utf-8"))
    runs = {check["name"]: check["run"] for check in area["check"]}
    assert runs["requirements_lock"] == ["python3", "export/scripts/gen_requirements_lock.py", "--check"]


def test_the_files_of_the_lock_have_an_owner() -> None:
    owners = tomllib.loads((ROOT / "export" / "owners.d" / "gate.toml").read_text(encoding="utf-8"))
    owned = {pattern for area in owners.values() if isinstance(area, dict) for pattern in area.get("paths", [])} \
        or {pattern for pattern in _patterns(owners)}
    for name in ("export/gate/requirements.lock", "export/gate/requirements.base.lock",
                 "export/gate/requirements.variants.toml", "export/scripts/gen_requirements_lock.py"):
        assert name in owned, name


def _patterns(table: object) -> list[str]:
    found: list[str] = []
    if isinstance(table, dict):
        for value in table.values():
            found += _patterns(value)
    elif isinstance(table, list):
        for value in table:
            found += [value] if isinstance(value, str) else _patterns(value)
    return found
