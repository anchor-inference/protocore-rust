# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Private attributes (``PrivateAttr``) of a native model, against Pydantic's.

Two native probes (one frozen, one mutable) declare ``private = [("_log",
dict factory), ("_count", 0)]``; two Pydantic models with the same fields and
``PrivateAttr(default_factory=dict)`` / ``PrivateAttr(default=0)`` are the
reference. The same script of operations runs on each and the outcomes are
compared: defaults and their identity, assignment, what the dumps and
``model_fields`` leave out, equality, copies (shallow shares the objects, deep
does not), pickle state.
"""
from __future__ import annotations

import copy
import pickle
from typing import Any

import pydantic
import pytest
from pydantic import BaseModel, ConfigDict, PrivateAttr

from protocore import _rs

DATA = {"tool_call_id": "c", "name": "n", "arguments_json": "{}", "success": True}


class _Fields(BaseModel):
    model_config = ConfigDict(frozen=True)
    tool_call_id: str
    name: str
    arguments_json: str
    success: bool
    duration_ms: int = 0
    error: str | None = None
    _log: dict = PrivateAttr(default_factory=dict)
    _count: int = PrivateAttr(default=0)


class RefFrozen(_Fields):
    pass


class RefMutable(BaseModel):
    tool_call_id: str
    name: str
    arguments_json: str
    success: bool
    duration_ms: int = 0
    error: str | None = None
    _log: dict = PrivateAttr(default_factory=dict)
    _count: int = PrivateAttr(default=0)


PAIRS = {
    "frozen": (RefFrozen, _rs._PrivateProbe),
    "mutable": (RefMutable, _rs._PrivateMutableProbe),
}


def _outcome(call) -> Any:
    try:
        return ("ok", call())
    except pydantic.ValidationError as error:
        return ("ValidationError", [(x["type"], x["loc"]) for x in error.errors()])
    except Exception as error:  # noqa: BLE001 - the outcome is what is compared
        return (type(error).__name__, str(error).replace("RefFrozen", "X").replace("RefMutable", "X").replace("ToolCallRecord", "X"))


def _same_state(make) -> dict:
    """The script: everything it asks is a value both sides can be compared on."""
    out: dict[str, Any] = {}
    a, b = make(), make()
    out["defaults"] = (a._log, a._count, a.__pydantic_private__)
    out["own_dict_per_instance"] = a._log is not b._log
    out["not_in_dict"] = ("_log" in a.__dict__, "_count" in a.__dict__)
    out["not_in_dump"] = (sorted(a.model_dump()), sorted(a.model_dump(mode="json")))
    out["not_in_fields"] = sorted(type(a).model_fields)
    out["eq_fresh"] = a == b
    a._log["k"] = [1]
    out["write_through"] = (a._log, a.__pydantic_private__ is not None)
    out["eq_after_write"] = a == b
    out["ne_hash_free"] = a != b
    b._log["k"] = [1]
    out["eq_after_same_write"] = a == b
    out["assign"] = _outcome(lambda: setattr(a, "_count", 5))
    out["assigned"] = a._count
    out["assign_log"] = _outcome(lambda: setattr(a, "_log", {"z": 1}))
    out["eq_after_assign"] = a == b
    out["undeclared_read"] = _outcome(lambda: a._nope)
    out["delete"] = _outcome(lambda: delattr(a, "_count"))
    out["read_deleted"] = _outcome(lambda: a._count)
    a2 = make()
    a2._log["k"] = {"deep": [1]}
    shallow = a2.model_copy()
    out["shallow_copy_eq"] = shallow == a2
    out["shallow_private_dict_is_new"] = shallow._log is not a2._log
    out["shallow_values_shared"] = shallow._log["k"] is a2._log["k"]
    shallow._log["added"] = 1
    out["shallow_isolated"] = "added" in a2._log
    deep = a2.model_copy(deep=True)
    out["deep_copy_eq"] = deep == a2
    out["deep_values_not_shared"] = deep._log["k"] is not a2._log["k"]
    out["copy_copy"] = (copy.copy(a2)._log is not a2._log, copy.copy(a2)._log["k"] is a2._log["k"])
    out["deepcopy"] = (copy.deepcopy(a2)._log == a2._log, copy.deepcopy(a2)._log["k"] is not a2._log["k"])
    updated = a2.model_copy(update={"name": "other"})
    out["update_copy"] = (updated.name, updated._log == a2._log, updated._log is not a2._log)
    state = a2.__getstate__()
    out["state_private"] = state["__pydantic_private__"]
    out["state_keys"] = sorted(state)
    return out


@pytest.mark.parametrize("kind", ["frozen", "mutable"])
def test_a_private_attribute_behaves_as_pydantics(kind: str) -> None:
    ref, native = PAIRS[kind]
    expected = _same_state(lambda: ref(**DATA))
    got = _same_state(lambda: native(**DATA))
    assert got == expected


@pytest.mark.parametrize("kind", ["frozen", "mutable"])
def test_every_way_of_making_one_gives_it_its_own_privates(kind: str) -> None:
    ref, native = PAIRS[kind]
    for cls in (ref, native):
        made = [
            cls(**DATA),
            cls.model_validate(DATA),
            cls.model_validate_json('{"tool_call_id":"c","name":"n","arguments_json":"{}","success":true}'),
            cls.model_construct(**DATA),
        ]
        assert all(m._log == {} and m._count == 0 for m in made)
        assert len({id(m._log) for m in made}) == len(made)

        class Sub(cls):  # a Python subclass is no different
            pass

        sub = Sub(**DATA)
        assert sub._log == {} and sub._log is not Sub(**DATA)._log


@pytest.mark.parametrize("kind", ["frozen", "mutable"])
def test_pickle_carries_the_private_attributes(kind: str) -> None:
    ref, native = PAIRS[kind]
    original = ref(**DATA)
    original._log["k"] = [1, 2]
    original._count = 3
    again = pickle.loads(pickle.dumps(original))
    assert (again._log, again._count) == ({"k": [1, 2]}, 3) and again == original

    mine = native(**DATA)
    mine._log["k"] = [1, 2]
    mine._count = 3
    # The probe is published under a private name, so pickle cannot look its
    # class up by name; the reduction itself is what a real model pickles by.
    rebuild, args = mine.__reduce__()
    restored = rebuild(*pickle.loads(pickle.dumps(args)))
    assert (restored._log, restored._count) == ({"k": [1, 2]}, 3) and restored == mine
    assert restored._log is not mine._log
    restored._log["k"].append(3)
    assert restored != mine


def test_a_model_that_declares_none_has_none() -> None:
    plain = _rs._ModelProbe(**DATA)
    assert plain.__pydantic_private__ is None
    assert plain.__getstate__()["__pydantic_private__"] is None
    with pytest.raises(AttributeError):
        plain._log  # noqa: B018
