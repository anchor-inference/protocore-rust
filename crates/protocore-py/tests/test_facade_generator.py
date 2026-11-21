# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The facade generator's rules for dataclasses and the fragments that choose them.

A dataclass of the pin is a stand-in until the extension builds it; an area
may instead have the facade copy a field-only one verbatim by listing it under
``dataclass_python`` in its fragment of ``export/facade/native.d/``. These
tests run the generator's own functions against the pinned tree and a
fragment directory of their own, so they change nothing in the repository.
"""
from __future__ import annotations

import ast
import os
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(REPO_ROOT / "export" / "scripts"))

import gen_facade  # noqa: E402
from _owners import load as load_owners  # noqa: E402

FIELD_ONLY = "protocore.contracts.background.AgentRef"
WITH_METHODS = "protocore.contracts.background.TaskRecord"
REQUIRED = "protocore.contracts.run_state.RunScopedState"


@pytest.fixture(scope="module")
def modules() -> dict[str, gen_facade.Module]:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        root = Path(os.environ["PROTOCORE_PINNED_TREE"])
    else:
        from _upstream import pinned_tree

        root = pinned_tree()
    return gen_facade.load_modules(root)


def _area_of(qualname: str) -> str:
    module = qualname.rpartition(".")[0][len("protocore."):].replace(".", "/")
    return load_owners().owner_of(f"python/protocore/{module}.py")


def _fragments(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, **lists: list[str]) -> None:
    """Point the generator at one fragment, of the area that owns the names' module."""
    area = _area_of(next(iter(lists.values()))[0])
    body = [f'area = "{area}"'] + [f"{key} = {value!r}".replace("'", '"') for key, value in lists.items()]
    (tmp_path / f"{area}.toml").write_text("\n".join(body) + "\n", encoding="utf-8")
    monkeypatch.setattr(gen_facade, "NATIVE_FRAGMENTS", tmp_path)


def _render(modules: dict[str, gen_facade.Module], qualname: str, copied: dict[str, set[str]]) -> gen_facade.Rendered:
    path = qualname.rpartition(".")[0][len("protocore."):].replace(".", "/")
    classifier = gen_facade.Classifier(modules, set())
    return gen_facade.render(modules[path], classifier, set(), "0000000", {}, copied)


def test_a_dataclass_is_a_stand_in_by_default(modules: dict[str, gen_facade.Module]) -> None:
    rendered = _render(modules, FIELD_ONLY, {})
    assert 'AgentRef = _Unbuilt("protocore.contracts.background.AgentRef")' in rendered.text
    assert "AgentRef" in rendered.stubs


def test_a_listed_field_only_dataclass_is_copied_verbatim(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fragments(tmp_path, monkeypatch, dataclass_python=[FIELD_ONLY])
    built, copied = gen_facade.load_fragments(modules)
    assert built == {} and copied == {"contracts/background": {"AgentRef"}}
    rendered = _render(modules, FIELD_ONLY, copied)
    pin_class = modules["contracts/background"].classes["AgentRef"]
    copies = [n for n in ast.parse(rendered.text).body if isinstance(n, ast.ClassDef) and n.name == "AgentRef"]
    assert len(copies) == 1 and ast.dump(copies[0]) == ast.dump(pin_class)
    assert "AgentRef" in rendered.verbatim and "AgentRef" not in rendered.stubs
    assert rendered.kind == "hybrid"


@pytest.mark.parametrize(
    ("name", "why"),
    [
        (WITH_METHODS, "with functions"),
        (REQUIRED, "native_required"),
        ("protocore.contracts.background.NoSuchClass", "binds no"),
        ("protocore.contracts.background.__all__", "no @dataclass"),
    ],
)
def test_a_fragment_cannot_copy_what_is_not_a_field_only_dataclass(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch, name: str, why: str,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _fragments(tmp_path, monkeypatch, dataclass_python=[name])
    with pytest.raises(SystemExit):
        gen_facade.load_fragments(modules)
    assert why in capsys.readouterr().err


def test_a_name_cannot_be_both_built_and_copied(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _fragments(tmp_path, monkeypatch, names=[FIELD_ONLY], dataclass_python=[FIELD_ONLY])
    with pytest.raises(SystemExit):
        gen_facade.load_fragments(modules)
    assert "is in both" in capsys.readouterr().err


def test_a_fragment_of_another_area_is_refused_and_names_owners_d(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    owner = _area_of(FIELD_ONLY)
    other = "facade" if owner != "facade" else "gate"
    (tmp_path / f"{other}.toml").write_text(f'area = "{other}"\ndataclass_python = ["{FIELD_ONLY}"]\n', encoding="utf-8")
    monkeypatch.setattr(gen_facade, "NATIVE_FRAGMENTS", tmp_path)
    with pytest.raises(SystemExit):
        gen_facade.load_fragments(modules)
    err = capsys.readouterr().err
    assert f"belongs to area {owner}" in err and "export/owners.d/" in err


def test_the_installed_stub_types_the_stand_in() -> None:
    import protocore

    stub = Path(protocore.__file__).with_name("_rs") / "__init__.pyi"
    assert stub.is_file(), "the wheel carries protocore/_rs/__init__.pyi"
    from protocore import _rs

    assert Path(_rs.__file__).suffix == ".so", "the import still finds the compiled module, not the stub package"
    tree = ast.parse(stub.read_text(encoding="utf-8"))
    declared = {n.name for n in tree.body if isinstance(n, (ast.ClassDef, ast.FunctionDef))}
    assert {"_Unbuilt", "UnbuiltError", "unbuilt_names", "unbuilt_hits", "__getattr__"} <= declared


QUERY_NAME = "protocore.runtime.query._logger"


class _OwnersWithFragment:
    """The real owners, plus a fragment outside the repository owned by ``area``."""

    def __init__(self, fragment: Path, area: str) -> None:
        self._real = load_owners()
        self._fragment = str(fragment)
        self._area = area
        self.areas = self._real.areas

    def owner_of(self, path: str) -> str | None:
        return self._area if path == self._fragment else self._real.owner_of(path)


def _part_fragment(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, module_area: str | None, owned: bool) -> None:
    lines = ['area = "part"', f'names = ["{QUERY_NAME}"]']
    if module_area is not None:
        lines.insert(1, f'module_area = "{module_area}"')
    fragment = tmp_path / "part.toml"
    fragment.write_text("\n".join(lines) + "\n", encoding="utf-8")
    monkeypatch.setattr(gen_facade, "NATIVE_FRAGMENTS", tmp_path)
    if owned:
        monkeypatch.setattr(gen_facade, "load_owners", lambda: _OwnersWithFragment(fragment, "part"))


def test_a_fragment_with_module_area_builds_names_of_that_areas_module(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    owner = _area_of(QUERY_NAME)
    _part_fragment(tmp_path, monkeypatch, module_area=owner, owned=True)
    built, _ = gen_facade.load_fragments(modules)
    assert built == {"runtime/query": {"_logger"}}


def test_a_fragment_without_module_area_is_refused_as_before(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    owner = _area_of(QUERY_NAME)
    _part_fragment(tmp_path, monkeypatch, module_area=None, owned=True)
    with pytest.raises(SystemExit):
        gen_facade.load_fragments(modules)
    err = capsys.readouterr().err
    assert f"belongs to area {owner}, not part" in err and "export/owners.d/" in err


def test_a_fragment_with_module_area_must_be_owned_by_its_own_area(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _part_fragment(tmp_path, monkeypatch, module_area=_area_of(QUERY_NAME), owned=False)
    with pytest.raises(SystemExit):
        gen_facade.load_fragments(modules)
    assert "must be owned by area part" in capsys.readouterr().err


def test_a_fragment_cannot_name_an_unknown_module_area(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _part_fragment(tmp_path, monkeypatch, module_area="no-such-area", owned=True)
    with pytest.raises(SystemExit):
        gen_facade.load_fragments(modules)
    assert "is not an area of export/owners.d/" in capsys.readouterr().err


# ---- pin_modules: a module kept as the pin's file ---------------------------

PURE_MODULE = "protocore.contracts.snapshot"


def _pin_modules(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, area: str, *qualnames: str, names: str = "") -> None:
    listed = ", ".join(f'"{q}"' for q in qualnames)
    body = f'area = "{area}"\npin_modules = [{listed}]\n' + (f'names = ["{names}"]\n' if names else "")
    (tmp_path / f"{area}.toml").write_text(body, encoding="utf-8")
    monkeypatch.setattr(gen_facade, "NATIVE_FRAGMENTS", tmp_path)


def test_a_listed_module_is_kept_as_the_pins_file(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    area = load_owners().owner_of("python/protocore/contracts/snapshot.py")
    _pin_modules(tmp_path, monkeypatch, area, PURE_MODULE)
    assert gen_facade.load_pin_modules(modules) == {"contracts/snapshot": area}


@pytest.mark.parametrize(
    ("qualname", "why"),
    [
        ("protocore.contracts.no_such_module", "the pin has no module"),
        ("protocore.runtime.token_counting", "is a shim of the generator already"),
        ("protocore.contracts.session", "imports from the package"),
    ],
)
def test_a_module_that_cannot_load_on_its_own_or_is_not_the_areas_is_refused(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], qualname: str, why: str,
) -> None:
    module = qualname[len("protocore."):].replace(".", "/")
    area = load_owners().owner_of(f"python/protocore/{module}.py") or "snapshot"
    _pin_modules(tmp_path, monkeypatch, area, qualname)
    with pytest.raises(SystemExit):
        gen_facade.load_pin_modules(modules)
    assert why in capsys.readouterr().err


def test_a_module_of_another_area_is_refused(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _pin_modules(tmp_path, monkeypatch, "gate", PURE_MODULE)
    with pytest.raises(SystemExit):
        gen_facade.load_pin_modules(modules)
    assert "belongs to area snapshot, not gate" in capsys.readouterr().err


def test_a_kept_module_cannot_also_take_names_from_the_extension(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    _pin_modules(tmp_path, monkeypatch, "snapshot", PURE_MODULE, names=f"{PURE_MODULE}.migrate_snapshot")
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        root = Path(os.environ["PROTOCORE_PINNED_TREE"])
    else:
        from _upstream import pinned_tree

        root = pinned_tree()
    with pytest.raises(SystemExit, match="keeps as the pin's file"):
        gen_facade.build(root)


# ---- pin_python_modules: a module kept as the pin's file, importing the package --

SUBCLASSED_MODULE = "protocore.tests_support.adapters"


def _pin_python_modules(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, area: str, *qualnames: str) -> None:
    listed = ", ".join(f'"{q}"' for q in qualnames)
    (tmp_path / f"{area}.toml").write_text(f'area = "{area}"\npin_python_modules = [{listed}]\n', encoding="utf-8")
    monkeypatch.setattr(gen_facade, "NATIVE_FRAGMENTS", tmp_path)


def test_a_module_whose_classes_a_host_subclasses_is_kept_although_it_imports_the_package(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    area = load_owners().owner_of("python/protocore/tests_support/adapters.py")
    _pin_python_modules(tmp_path, monkeypatch, area, SUBCLASSED_MODULE)
    assert gen_facade.load_pin_modules(modules) == {"tests_support/adapters": area}


def test_a_module_that_imports_the_package_is_still_refused_as_a_pure_one(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    area = load_owners().owner_of("python/protocore/tests_support/adapters.py")
    _pin_modules(tmp_path, monkeypatch, area, SUBCLASSED_MODULE)
    with pytest.raises(SystemExit):
        gen_facade.load_pin_modules(modules)
    assert "pin_modules: the pin's tests_support/adapters.py imports from the package" in capsys.readouterr().err


@pytest.mark.parametrize(
    ("qualname", "why"),
    [
        ("protocore.tests_support.no_such_module", "pin_python_modules: the pin has no module"),
        ("protocore.testing", "pin_python_modules: protocore.testing is a shim of the generator already"),
    ],
)
def test_a_subclassed_module_is_held_to_the_other_checks(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], qualname: str, why: str,
) -> None:
    area = load_owners().owner_of("python/protocore/tests_support/adapters.py")
    _pin_python_modules(tmp_path, monkeypatch, area, qualname)
    with pytest.raises(SystemExit):
        gen_facade.load_pin_modules(modules)
    assert why in capsys.readouterr().err


def test_a_subclassed_module_of_another_area_is_refused(
    modules: dict[str, gen_facade.Module], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _pin_python_modules(tmp_path, monkeypatch, "gate", SUBCLASSED_MODULE)
    with pytest.raises(SystemExit):
        gen_facade.load_pin_modules(modules)
    assert "belongs to area providers, not gate" in capsys.readouterr().err
