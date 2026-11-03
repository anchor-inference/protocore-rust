# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A field frozen by ``freeze_json`` (``frozen_json = [...]``), against Pydantic's.

The reference is a Pydantic model with the pin's validator and serialiser
(``freeze_json`` after validation, ``thaw_json`` on dump), the native side the
``Event`` probe with its ``payload`` declared ``frozen_json``. The same script
runs on both: what the field holds (a ``MappingProxyType`` over frozen values,
a tuple for a list), what a dump, ``==`` and ``hash`` say, and which copies and
pickles fail, and how.
"""
from __future__ import annotations

import copy
import pickle
import types
from collections.abc import Mapping
from datetime import UTC, datetime
from typing import Any

from pydantic import BaseModel, ConfigDict, Field, field_serializer, field_validator

from protocore import _rs


def freeze_json(value: Any) -> Any:
    if isinstance(value, dict):
        return types.MappingProxyType({key: freeze_json(item) for key, item in value.items()})
    if isinstance(value, list):
        return tuple(freeze_json(item) for item in value)
    return value


def thaw_json(value: Any) -> Any:
    if isinstance(value, Mapping):
        return {key: thaw_json(item) for key, item in value.items()}
    if isinstance(value, tuple):
        return [thaw_json(item) for item in value]
    return value


class Ref(BaseModel):
    model_config = ConfigDict(frozen=True)

    id: str = "e"
    run_id: str
    name: str
    payload: Mapping[str, Any] = Field(default_factory=dict, validate_default=True)
    created_at: datetime = Field(default_factory=lambda: datetime.now(UTC))

    @field_validator("payload", mode="after")
    @classmethod
    def _freeze(cls, value: Mapping[str, Any]) -> Mapping[str, Any]:
        return freeze_json(dict(value))

    @field_serializer("payload")
    def _thaw(self, value: Mapping[str, Any]) -> dict[str, Any]:
        return thaw_json(value)


NATIVE = _rs._FrozenJsonProbe
STAMP = datetime(2026, 1, 1, tzinfo=UTC)
PAYLOAD = {"a": [1, {"b": [2, 3]}], "c": {"d": {"e": 1}}, "s": "x"}


def _shape(value: Any) -> Any:
    """What a held value is, as types, so containers of either side compare."""
    if isinstance(value, types.MappingProxyType):
        return ("proxy", {k: _shape(v) for k, v in value.items()})
    if isinstance(value, dict):
        return ("dict", {k: _shape(v) for k, v in value.items()})
    if isinstance(value, (list, tuple)):
        return (type(value).__name__, [_shape(v) for v in value])
    return value


def _outcome(call) -> Any:
    try:
        return ("ok", call())
    except Exception as error:  # noqa: BLE001 - the outcome is what is compared
        return (type(error).__name__, str(error))


def _pickled(event: Any) -> str:
    # The native probe is published under a private name, so pickle cannot look
    # its class up by name; the reduction is what a real model pickles by.
    if isinstance(event, BaseModel):
        pickle.dumps(event)
    else:
        pickle.dumps(event.__reduce__()[1])
    return "pickled"


def _script(cls) -> dict[str, Any]:
    kw = {"id": "e", "run_id": "r", "name": "n", "created_at": STAMP}
    out: dict[str, Any] = {}
    made = {
        "kwargs": cls(**kw, payload=PAYLOAD),
        "validate": cls.model_validate({**kw, "payload": PAYLOAD}),
        "json": cls.model_validate_json(
            '{"id":"e","run_id":"r","name":"n","created_at":"2026-01-01T00:00:00Z",'
            '"payload":{"a":[1,{"b":[2,3]}],"c":{"d":{"e":1}},"s":"x"}}'
        ),
        "default": cls(**kw),
    }
    for how, event in made.items():
        out[f"{how}.held"] = _shape(event.payload)
        out[f"{how}.type"] = type(event.payload).__name__
        out[f"{how}.dump"] = _shape(event.model_dump()["payload"])
        out[f"{how}.dump_json"] = event.model_dump(mode="json")["payload"]
        out[f"{how}.dump_text"] = event.model_dump_json().count("payload")
        out[f"{how}.eq_self"] = event == cls(**kw, payload=thaw_json(event.payload))
        out[f"{how}.hash"] = _outcome(lambda e=event: hash(e) is not None)
        out[f"{how}.copy"] = _shape(copy.copy(event).payload)
        out[f"{how}.model_copy"] = _shape(event.model_copy().payload)
        out[f"{how}.shared"] = event.model_copy().payload is event.payload
        out[f"{how}.deepcopy"] = _outcome(lambda e=event: copy.deepcopy(e) and "copied")
        out[f"{how}.model_copy_deep"] = _outcome(lambda e=event: e.model_copy(deep=True) and "copied")
        out[f"{how}.pickle"] = _outcome(lambda e=event: _pickled(e)) if how == "default" else None
        out[f"{how}.fields_set"] = sorted(event.model_fields_set)
        out[f"{how}.edit"] = _outcome(lambda e=event: e.payload.__setitem__("x", 1))
        out[f"{how}.copy_other_field"] = _shape(event.model_copy(update={"name": "m"}).payload)
    event = made["kwargs"]
    out["update_payload"] = _shape(event.model_copy(update={"payload": {"z": [1]}}).payload)
    out["construct"] = _shape(cls.model_construct(**kw, payload={"z": [1]}).payload)
    out["construct_default"] = _shape(cls.model_construct(**kw).payload)
    out["validate_instance_field"] = _shape(
        cls.model_validate({**kw, "payload": made["kwargs"].payload}).payload
    )
    out["eq_other"] = event == cls(**kw, payload={"a": 1})
    return out


def test_a_frozen_json_field_is_what_the_pins_validator_makes_of_it() -> None:
    expected = _script(Ref)
    got = _script(NATIVE)
    assert got.keys() == expected.keys()
    wrong = {k: {"pin": expected[k], "wheel": got[k]} for k in expected if got[k] != expected[k]}
    assert not wrong, wrong


def test_the_script_asks_about_frozen_values() -> None:
    held = _script(NATIVE)
    assert held["kwargs.type"] == "mappingproxy"
    assert held["kwargs.held"][1]["a"] == ("tuple", [1, ("proxy", {"b": ("tuple", [2, 3])})])
    assert held["kwargs.deepcopy"][0] == "TypeError"
    assert "mappingproxy" in held["kwargs.deepcopy"][1]
    assert held["default.pickle"][0] == "TypeError"
    assert held["kwargs.dump"][0] == "dict"
    assert held["kwargs.dump"][1]["a"] == ("list", [1, ("dict", {"b": ("list", [2, 3])})])


def test_a_mapping_view_is_taken_as_the_mapping_it_views() -> None:
    first = NATIVE(id="e", run_id="r", name="n", created_at=STAMP, payload={"a": [1]})
    again = NATIVE(id="e", run_id="r", name="n", created_at=STAMP, payload=first.payload)
    assert again == first and again.model_dump()["payload"] == {"a": [1]}
