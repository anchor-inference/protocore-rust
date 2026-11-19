# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The stand-in the facade binds for a name that is not built yet."""
from __future__ import annotations

import dataclasses
import json
import os
import subprocess
import sys
from typing import Union

import pytest

from protocore import _rs
from protocore._rs import UnbuiltError, _Unbuilt


@pytest.fixture
def stub() -> _Unbuilt:
    return _Unbuilt("protocore.example.Thing")


def test_error_is_a_not_implemented_error() -> None:
    assert issubclass(UnbuiltError, NotImplementedError)


def test_prints_its_name(stub: _Unbuilt) -> None:
    assert repr(stub) == "<unbuilt protocore.example.Thing>"
    assert stub.__name__ == "Thing"
    assert stub.__qualname__ == "Thing"
    assert stub.__module__ == "protocore.example"
    assert stub.__unbuilt__ == "protocore.example.Thing"


@pytest.mark.parametrize(
    "use",
    [
        lambda s: s(),
        lambda s: s(1, key=2),
        lambda s: s.attribute,
        lambda s: isinstance(object(), s),
        lambda s: issubclass(int, s),
        lambda s: iter(s),
        lambda s: bool(s),
        lambda s: len(s),
        lambda s: 1 in s,
        lambda s: int(s),
        lambda s: float(s),
        lambda s: [0][s],
        lambda s: s["key"],
        lambda s: s[0],
        lambda s: s[int, "key"],
        lambda s: s == 3,
        lambda s: s == "text",
        lambda s: s != [],
        lambda s: s < 3,
        lambda s: s < s,
        lambda s: s + 1,
        lambda s: 1 + s,
        lambda s: s - 1,
        lambda s: 2 * s,
        lambda s: s / 2,
        lambda s: s // 2,
        lambda s: s % 2,
        lambda s: -s,
        lambda s: abs(s),
    ],
)
def test_every_use_raises_naming_it(stub: _Unbuilt, use) -> None:
    with pytest.raises(UnbuiltError, match=r"protocore\.example\.Thing"):
        use(stub)


def test_dunders_read_as_absent_and_count_as_a_use(stub: _Unbuilt) -> None:
    before = _rs.unbuilt_hits()
    assert not hasattr(stub, "__wrapped__")
    assert getattr(stub, "__origin__", None) is None
    with pytest.raises(TypeError):
        dataclasses.fields(stub)
    assert _rs.unbuilt_hits() >= before + 3


def test_identity_comparisons_and_hash(stub: _Unbuilt) -> None:
    other = _Unbuilt("protocore.example.Other")
    assert stub == stub
    assert stub != other
    assert stub != None  # noqa: E711
    assert stub != Union
    assert (stub == int) is False
    assert len({stub, stub, other}) == 2


def test_hash_counts_as_a_use(stub: _Unbuilt) -> None:
    before = _rs.unbuilt_hits()
    assert stub not in frozenset({"a", "b"})
    assert {stub: 1}.get(stub) == 1
    assert _rs.unbuilt_hits() >= before + 3

def test_goes_into_a_union_and_a_subscript(stub: _Unbuilt) -> None:
    assert (stub | None) == Union[stub, None]
    assert (None | stub) == Union[None, stub]
    assert stub[int] is stub
    assert stub[int, str] is stub
    assert stub[None] is stub
    assert stub[[int], str] is stub
    assert stub[Union[int, str]] is stub
    assert stub[stub] is stub
    assert stub[...] is stub


def test_text_counts_as_a_use(stub: _Unbuilt) -> None:
    before = _rs.unbuilt_hits()
    assert str(stub) == "<unbuilt protocore.example.Thing>"
    assert _rs.unbuilt_hits() == before + 1


def test_subclass_imports_and_refuses_construction(stub: _Unbuilt) -> None:
    class Derived(stub):  # type: ignore[misc, valid-type]
        def __init__(self) -> None:
            raise AssertionError("never reached")

    @dataclasses.dataclass
    class Data(stub):  # type: ignore[misc, valid-type]
        value: int = 1

    assert Derived.__mro__[1].__unbuilt__ == "protocore.example.Thing"
    with pytest.raises(UnbuiltError, match=r"protocore\.example\.Thing"):
        Derived()
    with pytest.raises(UnbuiltError, match=r"protocore\.example\.Thing"):
        Data()


def test_same_base_for_every_subclass(stub: _Unbuilt) -> None:
    class A(stub):  # type: ignore[misc, valid-type]
        pass

    class B(stub):  # type: ignore[misc, valid-type]
        pass

    assert A.__mro__[1] is B.__mro__[1]


def test_names_are_recorded() -> None:
    _Unbuilt("protocore.example.Recorded")
    assert "protocore.example.Recorded" in _rs.unbuilt_names()


def test_hits_count_refusals(stub: _Unbuilt) -> None:
    before = _rs.unbuilt_hits()
    with pytest.raises(UnbuiltError):
        stub()
    assert _rs.unbuilt_hits() == before + 1


def test_no_name_is_a_stand_in_once_every_module_is_imported() -> None:
    """Every module of the package imported in a process of its own (this
    one records the stand-ins the tests above make): nothing is left
    unbuilt, so a name that becomes a stand-in again fails here."""
    script = (
        "import importlib, json, pkgutil, protocore, protocore._rs as rs\n"
        "names = [m.name for m in pkgutil.walk_packages(protocore.__path__, 'protocore.')]\n"
        "for name in names: importlib.import_module(name)\n"
        "print(json.dumps([len(names), rs.unbuilt_names()]))\n"
    )
    done = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=120,
                          env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert done.returncode == 0, done.stderr[-4000:]
    imported, left = json.loads(done.stdout.splitlines()[-1])
    assert imported > 150
    assert left == []
