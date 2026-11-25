# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The installed facade against the pin: files, kinds, names, dataclasses, types.

Each check is a mode of ``export/scripts/check_surface.py`` or
``gen_facade.py --check --installed``, run on the package this interpreter
imports - the wheel, not the source tree. ``PROTOCORE_PINNED_TREE`` names the
pinned checkout (the gate sets it); without it the scripts check it out.
"""
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = REPO_ROOT / "export" / "scripts"
sys.path.insert(0, str(SCRIPTS))

import check_surface  # noqa: E402

# Dataclasses of the pin an area binds natively without the dataclass
# emulation yet, by name, with whose work closes the gap. Such a class is an
# expected failure only while its one problem is that `dataclasses` does not
# know it: any other difference from the pin fails the test, and a class that
# has the pin's shape fails it too (the entry is stale), since the mark is
# strict.
KNOWN_DATACLASS_GAPS: dict[str, str] = {}


class DataclassGap(AssertionError):
    """The class's only difference from the pin is that it is not a dataclass."""


def _pinned() -> Path:
    if os.environ.get("PROTOCORE_PINNED_TREE"):
        return Path(os.environ["PROTOCORE_PINNED_TREE"])
    from _upstream import pinned_tree

    return pinned_tree()


def _run(script: str, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-P", str(SCRIPTS / script), *args, "--upstream", str(_pinned())],
        capture_output=True, text=True, cwd=str(REPO_ROOT), env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
    )


def _assert_ok(out: subprocess.CompletedProcess[str]) -> None:
    assert out.returncode == 0, out.stdout[-4000:] + out.stderr[-4000:]


def test_installed_package_is_what_the_pin_gives() -> None:
    _assert_ok(_run("gen_facade.py", "--check", "--installed", sys.executable))


def test_every_module_holds_only_what_its_kind_allows() -> None:
    _assert_ok(_run("check_surface.py", "--kinds", "--python", sys.executable))


def test_every_module_imports_with_the_pins_all_and_names() -> None:
    out = _run("check_surface.py", "--surface")
    _assert_ok(out)
    # Every module of the pin's package, counted in the pinned checkout.
    modules = sum(1 for _ in (_pinned() / "protocore").rglob("*.py"))
    assert f"{modules} modules" in out.stdout


def test_mypy_strict_reads_every_public_name_through_the_stubs() -> None:
    _assert_ok(_run("check_surface.py", "--mypy"))


def _built_dataclasses() -> list[object]:
    # Every module-level dataclass of the pin, not only the ones an `__all__`
    # names: a class the extension binds is checked wherever the pin keeps it.
    modules, table = check_surface.built_dataclasses(_pinned(), exported_only=False)
    params = []
    for entry, obj in table:
        if obj is None:
            continue
        marks = []
        if entry["name"] in KNOWN_DATACLASS_GAPS:
            marks.append(pytest.mark.xfail(reason=KNOWN_DATACLASS_GAPS[entry["name"]], raises=DataclassGap, strict=True))
        params.append(pytest.param(entry, obj, modules, id=entry["name"], marks=marks))
    return params


def test_every_known_gap_is_a_built_class() -> None:
    built = {param.id for param in _built_dataclasses()}
    assert set(KNOWN_DATACLASS_GAPS) <= built, sorted(set(KNOWN_DATACLASS_GAPS) - built)


@pytest.mark.parametrize(("entry", "obj", "modules"), _built_dataclasses())
def test_built_dataclass_has_the_pins_shape(entry: dict, obj: object, modules: dict) -> None:
    problems = check_surface.dataclass_problems(entry["name"], obj, modules, entry)
    if entry["name"] in KNOWN_DATACLASS_GAPS and problems == [check_surface.not_a_dataclass(entry["name"])]:
        raise DataclassGap(problems[0])
    assert problems == []


# --------------------------------------------------------------------------
# Natively bound frozen classes: what a program does with them
# --------------------------------------------------------------------------

def _samples() -> dict[str, object]:
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.tool_roles import ToolRole, ToolRoleMap
    from protocore.runtime.chain_parser import ChainOperator, CommandSegment
    from protocore.runtime.context.budgets import derive_budgets
    from protocore.runtime.run_work_budget import ChildRunGrant

    return {
        "CommandSegment": lambda: CommandSegment("ls -l", ("pwd",), ChainOperator.AND),
        "CommandSegment_defaults": lambda: CommandSegment("ls"),
        "TokenBudgets": lambda: derive_budgets(LoopConstants()),
        "ToolRoleMap": lambda: ToolRoleMap(),
        "ToolRoleMap_declared": lambda: ToolRoleMap.declare({"read": [list(ToolRole)[0]]}),
        "ChildRunGrant": lambda: ChildRunGrant(3, 3, "", 5),
    }


def _slotted_setattr(class_name: str) -> str:
    """What this interpreter raises for a name that is no field of a frozen
    `slots=True` dataclass named `class_name` (3.13 rewrote the text; 3.15
    raises `FrozenInstanceError`, as for a field, where it raised the
    `TypeError` of the method's `super()` call)."""
    import dataclasses

    cls = dataclasses.make_dataclass(class_name, [("x", int)], frozen=True, slots=True)
    try:
        setattr(cls(1), "not_a_field", 1)
    except (TypeError, dataclasses.FrozenInstanceError) as exc:
        return f"{type(exc).__name__}: {exc}"
    raise AssertionError("the assignment passed")


_MAPPINGPROXY = "TypeError: cannot pickle 'mappingproxy' object"

#: The pin's answers (its interpreter, the same operations): `pickle` and
#: `copy` rebuild an equal instance, a frozen field refuses assignment with
#: `FrozenInstanceError`, any other name with the `TypeError` of a slotted
#: dataclass's `super()` call (`FrozenInstanceError` from 3.15), and a `ToolRoleMap` neither hashes nor pickles
#: because its fields are mapping proxies.
PIN_FROZEN_BEHAVIOUR = {
    **{
        name: {
            "eq": True, "eq_other": False, "hash_eq": True, "pickle": True, "copy": True, "deepcopy": True,
            "setattr_new": _slotted_setattr(name.split("_")[0]),
            "delattr_field": "FrozenInstanceError: cannot delete field",
        }
        for name in ("CommandSegment", "CommandSegment_defaults", "TokenBudgets", "ChildRunGrant")
    },
    **{
        name: {
            "eq": True, "eq_other": False, "hash_eq": "TypeError: unhashable type: 'dict'",
            "pickle": _MAPPINGPROXY, "copy": True, "deepcopy": _MAPPINGPROXY,
            "setattr_new": _slotted_setattr(name.split("_")[0]),
            "delattr_field": "FrozenInstanceError: cannot delete field",
        }
        for name in ("ToolRoleMap", "ToolRoleMap_declared")
    },
}


def _outcome(fn):
    try:
        return fn()
    except Exception as exc:  # noqa: BLE001 - the outcome is the record
        return f"{type(exc).__name__}: {exc}"


@pytest.mark.parametrize("name", sorted(PIN_FROZEN_BEHAVIOUR))
def test_native_frozen_class_behaves_as_the_pins(name: str) -> None:
    import copy
    import pickle

    make = _samples()[name]
    a, b = make(), make()
    first = type(a).__match_args__[0]
    got = {
        "eq": _outcome(lambda: a == b),
        "eq_other": _outcome(lambda: a == object()),
        "hash_eq": _outcome(lambda: hash(a) == hash(b)),
        "pickle": _outcome(lambda: (lambda c: type(c) is type(a) and c == a)(pickle.loads(pickle.dumps(a)))),
        "copy": _outcome(lambda: copy.copy(a) == a),
        "deepcopy": _outcome(lambda: copy.deepcopy(a) == a),
        "setattr_new": _outcome(lambda: setattr(a, "not_a_field", 1)),
        "delattr_field": _outcome(lambda: delattr(a, first)).replace(f" {first!r}", ""),
    }
    assert got == PIN_FROZEN_BEHAVIOUR[name]


class QualifiedTypeName(AssertionError):
    """A message names the class by its qualified name."""


@pytest.mark.xfail(
    reason="a class the extension builds carries its module in tp_name, which CPython's operator errors "
           "print ('protocore.runtime.chain_parser.CommandSegment', the pin: 'CommandSegment'); PyO3 sets "
           "it from the class's module, and the types area's class factory is what can drop it",
    raises=QualifiedTypeName, strict=True,
)
def test_native_frozen_class_is_named_in_operator_errors_as_the_pins() -> None:
    a = _samples()["CommandSegment"]()
    message = _outcome(lambda: a < a)
    if message == ("TypeError: '<' not supported between instances of "
                   "'protocore.runtime.chain_parser.CommandSegment' and 'protocore.runtime.chain_parser.CommandSegment'"):
        raise QualifiedTypeName(message)
    assert message == "TypeError: '<' not supported between instances of 'CommandSegment' and 'CommandSegment'"
