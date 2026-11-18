# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A native model inside a Pydantic model, an ``Any`` field and a JSON schema.

The expected values are what the pin (a Pydantic ``BaseModel``) gives for the
same calls: a nested dump takes the options of the dump around it, a value in
an untyped field is serialised, a host model's schema carries the definitions
the native field names, a subclass's decorators run, ``vars()`` reads every
field in order.
"""
import datetime
import inspect
import json
from typing import Any, Optional

import pydantic
import pydantic_core
import pytest

from protocore import Message, MessageRole, TextBlock, ToolContext, ToolResult, tool
from protocore.contracts import types as contract_types
from protocore.contracts.types import Event, Todo

WHEN = datetime.datetime(2026, 1, 1, tzinfo=datetime.timezone.utc)


def _message() -> Message:
    return Message(role=MessageRole.user, content_blocks=[TextBlock(text="x")], metadata={"secret": 1},
                   created_at=WHEN)


class Host(pydantic.BaseModel):
    m: Message
    o: Optional[Message] = None
    items: list[Message] = []
    a: Any = None
    d: dict[str, Any] = {}


def _host() -> Host:
    m = _message()
    return Host(m=m, items=[m], a=m, d={"k": m})


# ---------------------------------------------------------------- nested dumps

def test_exclude_reaches_a_nested_native_model() -> None:
    dumped = _host().model_dump(exclude={"m": {"metadata"}, "items": {0: {"metadata"}}, "a": {"metadata"}})
    assert "metadata" not in dumped["m"]
    assert "metadata" not in dumped["items"][0]
    assert "metadata" not in dumped["a"]
    assert dumped["d"]["k"]["metadata"] == {"secret": 1}


def test_include_reaches_a_nested_native_model() -> None:
    dumped = _host().model_dump(include={"m": {"role"}, "a": {"role"}})
    assert dumped == {"m": {"role": MessageRole.user}, "a": {"role": MessageRole.user}}


def test_exclude_none_and_defaults_reach_a_nested_native_model() -> None:
    host = _host()
    assert "reasoning_content" not in host.model_dump(exclude_none=True)["m"]
    assert list(host.model_dump(exclude_defaults=True)["m"]["content_blocks"]) == [{"text": "x"}]


def test_mode_reaches_a_nested_native_model() -> None:
    assert _host().model_dump(mode="json")["m"]["created_at"] == "2026-01-01T00:00:00Z"


# ------------------------------------------------------- untyped fields (Any)

def test_a_native_model_in_an_event_payload_is_serialised() -> None:
    event = Event(run_id="r", name="n", payload={"m": _message()})
    payload = json.loads(event.model_dump_json())["payload"]
    assert payload["m"]["role"] == "user"
    assert payload["m"]["metadata"] == {"secret": 1}


def test_a_native_model_is_serialised_where_nothing_types_it() -> None:
    m = _message()
    assert pydantic_core.to_jsonable_python(m)["created_at"] == "2026-01-01T00:00:00Z"
    assert pydantic.TypeAdapter(Any).dump_python(m, mode="json")["role"] == "user"
    assert json.loads(_host().model_dump_json())["d"]["k"]["role"] == "user"


# --------------------------------------------------------------- JSON schemas

def test_a_host_model_schema_carries_the_native_fields_definitions() -> None:
    class W(pydantic.BaseModel):
        t: Todo

    assert W.model_json_schema() == {
        "$defs": {
            "Todo": {"description": "Single todo item written via TodoWrite tool.",
                     "properties": {"id": {"title": "Id", "type": "string"},
                                    "content": {"title": "Content", "type": "string"},
                                    "status": {"$ref": "#/$defs/TodoStatus", "default": "pending"},
                                    "created_at": {"format": "date-time", "title": "Created At",
                                                   "type": "string"}},
                     "required": ["content"], "title": "Todo", "type": "object"},
            "TodoStatus": {"enum": ["pending", "in_progress", "completed", "blocked"], "title": "TodoStatus",
                           "type": "string"},
        },
        "properties": {"t": {"$ref": "#/$defs/Todo"}},
        "required": ["t"], "title": "W", "type": "object",
    }


def _resolved(schema: dict) -> None:
    """Every ``$ref`` of ``schema`` names one of its ``$defs``."""
    defs = schema.get("$defs", {})

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str):
                assert ref.startswith("#/$defs/") and ref[8:] in defs, ref
            for item in node.values():
                walk(item)
        elif isinstance(node, list):
            for item in node:
                walk(item)

    walk(schema)


def _native_models() -> list[type]:
    found = []
    for obj in vars(contract_types).values():
        if (isinstance(obj, type) and "__get_pydantic_core_schema__" in obj.__dict__
                and "model_dump" in obj.__dict__ and not issubclass(obj, pydantic.BaseModel)):
            found.append(obj)
    return found


@pytest.mark.parametrize("mode", ["validation", "serialization"])
def test_every_contract_model_fits_in_a_host_schema(mode: str) -> None:
    models = _native_models()
    assert len(models) >= 25
    for cls in models:
        try:
            cls.model_json_schema()
        except pydantic.errors.PydanticInvalidForJsonSchema:
            continue
        holder = pydantic.create_model("Holder", x=(cls, ...), y=(Optional[list[cls]], None))
        _resolved(holder.model_json_schema(mode=mode))
        _resolved(pydantic.TypeAdapter(list[cls]).json_schema(mode=mode))


def test_a_tool_with_a_native_model_parameter_is_made() -> None:
    async def f(context: ToolContext, item: Todo) -> ToolResult: ...

    made = tool(name="t", description="d")(f)()
    item = made.definition.model_dump(mode="json")["parameters"]["properties"]["item"]
    assert item["$defs"]["TodoStatus"]["enum"] == ["pending", "in_progress", "completed", "blocked"]
    assert item["properties"]["status"]["$ref"] == "#/$defs/TodoStatus"


def test_the_serialization_schema_is_the_pins() -> None:
    # Message dumps through a serializer of its own, so a dump is any object.
    assert Message.model_json_schema(mode="serialization") == {"additionalProperties": True, "type": "object"}
    assert TextBlock.model_json_schema(mode="serialization") == {"additionalProperties": True, "type": "object"}
    assert Todo.model_json_schema(mode="serialization") == Todo.model_json_schema()


def test_ref_template_is_honoured() -> None:
    schema = Todo.model_json_schema(ref_template="#/components/schemas/{model}")
    assert schema["properties"]["status"]["$ref"] == "#/components/schemas/TodoStatus"


# ----------------------------------------------------------------------- vars

def test_vars_reads_every_field_in_declaration_order() -> None:
    m = _message()
    assert list(vars(m)) == ["role", "content_blocks", "reasoning_content", "reasoning_items", "created_at",
                             "metadata"]
    assert vars(m)["metadata"] == {"secret": 1}


# ------------------------------------------------------------------ subclasses

def test_a_subclass_dump_puts_its_fields_before_the_computed_ones() -> None:
    class MyMsg(Message):
        extra_field: int = 3

    made = MyMsg(role="user", content_blocks=[])
    assert list(made.model_dump()) == ["role", "content_blocks", "reasoning_content", "created_at", "metadata",
                                       "extra_field", "origin"]
    assert list(vars(made)) == ["role", "content_blocks", "reasoning_content", "reasoning_items", "created_at",
                                "metadata", "extra_field"]


def test_a_subclass_field_validator_refuses() -> None:
    class Validated(Message):
        @pydantic.field_validator("metadata")
        @classmethod
        def _v(cls, value: dict) -> dict:
            if "bad" in value:
                raise ValueError("bad meta")
            return value

    with pytest.raises(pydantic.ValidationError) as caught:
        Validated(role="user", content_blocks=[], metadata={"bad": 1})
    error = caught.value.errors()[0]
    assert error["type"] == "value_error" and error["loc"] == ("metadata",)
    assert "bad meta" in error["msg"]
    assert Validated(role="user", content_blocks=[], metadata={"ok": 1}).metadata == {"ok": 1}


def test_a_subclass_after_validator_replaces_the_value() -> None:
    class Tagged(Message):
        @pydantic.field_validator("metadata")
        @classmethod
        def _tag(cls, value: dict) -> dict:
            return {**value, "tagged": True}

    made = Tagged(role="user", content_blocks=[], metadata={"a": 1})
    assert made.metadata == {"a": 1, "tagged": True}
    assert made.model_dump()["metadata"] == {"a": 1, "tagged": True}
    # A default is not validated.
    assert Tagged(role="user", content_blocks=[]).metadata == {}


def test_a_subclass_model_validator_runs() -> None:
    class Checked(Message):
        @pydantic.model_validator(mode="after")
        def _check(self) -> "Checked":
            if not self.content_blocks:
                raise ValueError("empty")
            return self

    with pytest.raises(pydantic.ValidationError):
        Checked(role="user", content_blocks=[])
    assert Checked(role="user", content_blocks=[TextBlock(text="a")]).content_blocks


def test_a_subclass_computed_field_is_dumped() -> None:
    class Computed(Message):
        @pydantic.computed_field
        @property
        def n(self) -> int:
            return len(self.content_blocks)

    made = Computed(role="user", content_blocks=[])
    dumped = made.model_dump()
    assert dumped["n"] == 0
    assert list(dumped)[-2:] == ["origin", "n"]
    assert "n" not in made.model_dump(round_trip=True)


def test_a_subclass_model_serializer_shapes_the_dump() -> None:
    class Shaped(Message):
        @pydantic.model_serializer(mode="wrap")
        def _shape(self, handler: Any) -> dict:
            data = handler(self)
            return {"wrapped": data["role"]}

    made = Shaped(role="user", content_blocks=[])
    assert made.model_dump(mode="json") == {"wrapped": "user"}
    assert json.loads(made.model_dump_json()) == {"wrapped": "user"}


def test_a_subclass_field_serializer_shapes_the_field() -> None:
    class Serialised(Message):
        @pydantic.field_serializer("metadata")
        def _meta(self, value: dict) -> list:
            return sorted(value)

    made = Serialised(role="user", content_blocks=[], metadata={"b": 1, "a": 2})
    assert made.model_dump()["metadata"] == ["a", "b"]


def test_a_version_one_validator_on_a_subclass_runs() -> None:
    import warnings

    with warnings.catch_warnings():
        warnings.simplefilter("ignore")

        class Old(Message):
            @pydantic.validator("metadata")
            def _v(cls, value: dict) -> dict:
                if "bad" in value:
                    raise ValueError("bad meta")
                return value

    with pytest.raises(pydantic.ValidationError):
        Old(role="user", content_blocks=[], metadata={"bad": 1})
    assert Old(role="user", content_blocks=[], metadata={"ok": 1}).metadata == {"ok": 1}


# ---------------------------------------------------- isinstance: a deviation

def test_a_native_model_is_not_a_pydantic_basemodel() -> None:
    # Accepted deviation (docs/native.md, "Deviations accepted"): a native
    # class cannot be a subclass of BaseModel (instance layouts conflict), and
    # Pydantic 2.13 refuses virtual subclasses. The recipe a host uses instead
    # works.
    m = _message()
    assert not isinstance(m, pydantic.BaseModel)
    with pytest.raises(TypeError, match="lay-out conflict"):
        type("Both", (Message, pydantic.BaseModel), {})
    assert hasattr(type(m), "__pydantic_serializer__")
    assert pydantic_core.to_jsonable_python(m)["role"] == "user"
    assert inspect.isclass(type(m))


# ------------------------------------------------------------- LoopConstants

def test_loop_constants_nested_in_a_host_model() -> None:
    from protocore.contracts.runtime_constants import LoopConstants

    class Holder(pydantic.BaseModel):
        lc: LoopConstants
        a: Any = None

    constants = LoopConstants()
    holder = Holder(lc=constants, a=constants)
    first = next(iter(constants.model_dump()))
    dumped = holder.model_dump(include={"lc": {first}, "a": {first}})
    assert dumped == {"lc": {first: constants.model_dump()[first]}, "a": {first: constants.model_dump()[first]}}
    _resolved(Holder.model_json_schema())
    assert pydantic_core.to_jsonable_python(constants)[first] == constants.model_dump(mode="json")[first]
