# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""An attribute with a leading underscore that is no private attribute.

Pydantic keeps one in the instance ``__dict__``, on a frozen model too: it is
no field, so a dump, ``==``, ``hash`` and ``model_fields_set`` do not see it,
and a copy, a deep copy and pickle carry it. Native models, frozen and mutable,
are asked the same script as Pydantic models with the same fields.
"""
from __future__ import annotations

import copy
import pickle
from typing import Any

import pytest
from pydantic import BaseModel, ConfigDict

from protocore import _rs

DATA = {"tool_call_id": "c", "name": "n", "arguments_json": "{}", "success": True}


class _Body(BaseModel):
    tool_call_id: str
    name: str
    arguments_json: str
    success: bool
    duration_ms: int = 0
    error: str | None = None


class RefFrozen(_Body):
    model_config = ConfigDict(frozen=True)


class RefMutable(_Body):
    pass


PAIRS = {
    "frozen": (RefFrozen, _rs._ModelProbe),
    "mutable": (RefMutable, _rs._MutableProbe),
}


def _outcome(call) -> Any:
    try:
        return ("ok", call())
    except Exception as error:  # noqa: BLE001 - the outcome is what is compared
        text = str(error).replace("RefFrozen", "X").replace("RefMutable", "X").replace("ToolCallRecord", "X")
        return (type(error).__name__, text.split("\n")[0] if "validation error" in text else text)


def _script(make) -> dict[str, Any]:
    out: dict[str, Any] = {}
    a, b = make(), make()
    out["set"] = _outcome(lambda: setattr(a, "_zz", [1]))
    out["read"] = _outcome(lambda: a._zz)
    out["in_dict"] = sorted(a.__dict__)
    out["other_untouched"] = _outcome(lambda: b._zz)
    out["not_in_dump"] = sorted(a.model_dump())
    out["not_in_json"] = a.model_dump_json().count("_zz")
    out["fields_set"] = sorted(a.model_fields_set)
    out["iter"] = [name for name, _ in a]
    out["eq"] = (a == b, b == a)
    out["hash"] = _outcome(lambda: hash(a) == hash(b))
    out["pydantic_private"] = a.__pydantic_private__
    out["model_copy"] = _outcome(lambda: a.model_copy()._zz)
    out["model_copy_update"] = _outcome(lambda: a.model_copy(update={"name": "m"})._zz)
    out["copy"] = _outcome(lambda: copy.copy(a)._zz)
    out["deepcopy"] = _outcome(lambda: (copy.deepcopy(a)._zz, copy.deepcopy(a)._zz is not a._zz))
    out["rebind"] = _outcome(lambda: setattr(a, "_zz", 2))
    out["rebound"] = a._zz
    out["field_still_there"] = (a.name, a.success)
    out["dunder"] = _outcome(lambda: setattr(a, "__zz", 1))
    out["delete"] = _outcome(lambda: delattr(a, "_zz"))
    out["read_deleted"] = _outcome(lambda: a._zz)
    out["delete_again"] = _outcome(lambda: delattr(a, "_zz"))
    out["delete_unknown"] = _outcome(lambda: delattr(b, "_never"))
    out["read_unknown"] = _outcome(lambda: b._never)
    out["delete_undeclared"] = _outcome(lambda: delattr(b, "zzz"))
    return out


@pytest.mark.parametrize("kind", ["frozen", "mutable"])
def test_an_underscore_attribute_is_kept_as_pydantic_keeps_it(kind: str) -> None:
    ref, native = PAIRS[kind]
    expected = _script(lambda: ref(**DATA))
    got = _script(lambda: native(**DATA))
    wrong = {k: {"pin": expected[k], "wheel": got[k]} for k in expected if got[k] != expected[k]}
    assert not wrong, wrong


@pytest.mark.parametrize("kind", ["frozen", "mutable"])
def test_it_survives_pickle_and_unequal_fields_still_differ(kind: str) -> None:
    ref, native = PAIRS[kind]
    original = ref(**DATA)
    original._zz = {"k": 1}
    assert pickle.loads(pickle.dumps(original))._zz == {"k": 1}
    mine = native(**DATA)
    mine._zz = {"k": 1}
    rebuild, args = mine.__reduce__()
    assert rebuild(*pickle.loads(pickle.dumps(args)))._zz == {"k": 1}
    other = native(**{**DATA, "name": "other"})
    other._zz = {"k": 1}
    assert mine != other
