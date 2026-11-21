# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The class-level names of ``pydantic.BaseModel`` on the package's models: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_pydantic_api.py`` runs it on the reference
interpreter and on the wheel and compares.

Every name is called as a host calls it - ``model_rebuild`` with and without
``force``, after a field's default was changed and after it was set back (a
test fixture of a host does exactly this to ``LoopConstants``), the version 1
names with the warnings they raise (category, words, and the line they point
at) - and the answer is what came back, what was warned and what was raised.
"""
from __future__ import annotations

import json
import os
import sys
import tempfile
import warnings
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

NAMES = (
    "model_rebuild", "model_computed_fields", "model_post_init", "model_validate_strings",
    "model_parametrized_name", "dict", "json", "copy", "parse_obj", "parse_raw", "parse_file",
    "from_orm", "construct", "schema", "schema_json", "validate", "update_forward_refs",
)


def plain(value: Any) -> Any:
    """What a value says, comparable across interpreters."""
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if hasattr(value, "model_dump"):
        return {"class": type(value).__name__, "dump": plain(value.model_dump(mode="json")),
                "set": sorted(value.model_fields_set)}
    return type(value).__name__


def call(read: Callable[[], Any]) -> dict:
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            answer: dict = {"value": plain(read())}
        except Exception as error:  # noqa: BLE001 - the answer is the error
            answer = {"raised": type(error).__name__, "message": str(error).split("\n")[0]}
    answer["warned"] = [
        {"category": w.category.__name__, "message": str(w.message), "here": w.filename == __file__}
        for w in caught
        if not issubclass(w.category, RuntimeWarning)
    ]
    return answer


def ask() -> dict:
    from protocore.contracts.config import ConstantGroup
    from protocore.contracts.hooks import HookResult
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.llm import LLMResponseUsage as TokenUsage
    from protocore.contracts.types import Message, MessageRole, TextBlock

    out: dict = {}
    for cls in (HookResult, LoopConstants, Message, TokenUsage, TextBlock, ConstantGroup):
        out[f"{cls.__name__} answers"] = [name for name in NAMES if hasattr(cls, name)]
    out["ConstantGroup answers v2"] = [name for name in ("model_construct", "model_extra", "model_fields_set")
                                       if hasattr(ConstantGroup, name)]

    group = ConstantGroup(key="k", owner="o")
    out["ConstantGroup fields set"] = sorted(group.model_fields_set)
    out["ConstantGroup extra"] = group.model_extra
    out["ConstantGroup copy fields set"] = sorted(group.model_copy(update={"description": "d"}).model_fields_set)
    out["ConstantGroup validate fields set"] = sorted(
        ConstantGroup.model_validate({"key": "k", "owner": "o", "provisional": True}).model_fields_set)
    out["ConstantGroup validate_json fields set"] = sorted(
        ConstantGroup.model_validate_json('{"key": "k", "owner": "o"}').model_fields_set)
    out["ConstantGroup construct"] = call(lambda: [repr(ConstantGroup.model_construct(key="k", owner="o", bogus=1)),
                                                   sorted(ConstantGroup.model_construct(key="k", owner="o").model_fields_set)])
    out["ConstantGroup construct _fields_set"] = call(
        lambda: sorted(ConstantGroup.model_construct({"key"}, key="k", owner="o").model_fields_set))
    out["ConstantGroup construct equal"] = call(
        lambda: ConstantGroup.model_construct(key="k", owner="o") == group)

    result = HookResult(action="deny", reason="r")
    out["model_rebuild()"] = call(lambda: HookResult.model_rebuild())
    out["model_rebuild(force=True)"] = call(lambda: HookResult.model_rebuild(force=True))
    out["model_computed_fields HookResult"] = call(lambda: HookResult.model_computed_fields)
    out["model_computed_fields Message"] = call(lambda: {
        name: {"return_type": info.return_type.__name__, "description": info.description,
               "alias": info.alias, "repr": info.repr, "property": type(info.wrapped_property).__name__ != ""}
        for name, info in Message.model_computed_fields.items()})
    out["model_computed_fields Message same"] = Message.model_computed_fields is Message.model_computed_fields
    out["model_computed_fields of an instance"] = call(lambda: sorted(result.model_computed_fields))
    out["model_post_init"] = call(lambda: result.model_post_init(None))
    out["model_validate_strings"] = call(lambda: HookResult.model_validate_strings({"action": "deny", "reason": "x"}))
    out["model_validate_strings numbers"] = call(
        lambda: TokenUsage.model_validate_strings({"input_tokens": "3", "output_tokens": "4"}))
    out["model_validate_strings by_alias=False"] = call(
        lambda: HookResult.model_validate_strings({}, by_alias=False))
    out["model_parametrized_name"] = call(lambda: HookResult.model_parametrized_name((int,)))
    out["dict"] = call(lambda: result.dict())
    out["dict(exclude)"] = call(lambda: result.dict(exclude={"reason"}))
    out["json"] = call(lambda: result.json())
    out["json(encoder)"] = call(lambda: result.json(encoder=str))
    out["copy"] = call(lambda: result.copy())
    out["copy(update)"] = call(lambda: result.copy(update={"reason": "u"}))
    out["parse_obj"] = call(lambda: HookResult.parse_obj({"action": "modify"}))
    out["parse_raw"] = call(lambda: HookResult.parse_raw('{"action": "modify"}'))
    out["parse_raw bad"] = call(lambda: HookResult.parse_raw("{"))
    with tempfile.TemporaryDirectory() as folder:
        path = os.path.join(folder, "result.json")
        with open(path, "w") as handle:
            handle.write('{"action": "deny"}')
        out["parse_file"] = call(lambda: HookResult.parse_file(path))
    out["from_orm"] = call(lambda: HookResult.from_orm(result))
    out["construct"] = call(lambda: HookResult.construct(action="deny"))
    out["schema"] = call(lambda: HookResult.schema() == HookResult.model_json_schema())
    out["schema_json"] = call(lambda: json.loads(HookResult.schema_json()) == HookResult.model_json_schema())
    out["validate"] = call(lambda: HookResult.validate({"action": "deny"}))
    out["update_forward_refs"] = call(lambda: HookResult.update_forward_refs())
    out["update_forward_refs(localns)"] = call(lambda: HookResult.update_forward_refs(x=1))

    # A host's fixture: a default changed, the class rebuilt, then set back.
    name = "llm_transient_error_retry_backoff_base_seconds"
    field = LoopConstants.model_fields[name]
    original = field.default
    out["LoopConstants default"] = getattr(LoopConstants(), name)
    field.default = 0.0
    out["LoopConstants changed, not rebuilt"] = getattr(LoopConstants(), name)
    out["LoopConstants rebuilt"] = call(lambda: LoopConstants.model_rebuild(force=True))
    made = LoopConstants()
    out["LoopConstants after the rebuild"] = [getattr(made, name), sorted(made.model_fields_set)]
    out["LoopConstants model_validate after the rebuild"] = getattr(LoopConstants.model_validate({}), name)
    out["LoopConstants model_validate_json after the rebuild"] = getattr(LoopConstants.model_validate_json("{}"), name)
    out["LoopConstants given after the rebuild"] = getattr(LoopConstants(**{name: 2.0}), name)
    out["LoopConstants schema after the rebuild"] = LoopConstants.model_json_schema()["properties"][name]["default"]
    out["LoopConstants dump after the rebuild"] = call(lambda: LoopConstants().model_dump(exclude_defaults=True))
    field.default = original
    out["LoopConstants set back"] = call(lambda: LoopConstants.model_rebuild(force=True))
    out["LoopConstants after setting back"] = [getattr(LoopConstants(), name),
                                               LoopConstants.model_json_schema()["properties"][name]["default"]]

    # The same on a model of the model base.
    info = HookResult.model_fields["reason"]
    kept = info.default
    info.default = "changed"
    out["HookResult changed, not rebuilt"] = HookResult().reason
    out["HookResult rebuilt"] = call(lambda: HookResult.model_rebuild(force=True))
    out["HookResult after the rebuild"] = call(lambda: HookResult())
    out["HookResult model_construct after the rebuild"] = call(lambda: HookResult.model_construct())
    out["HookResult given after the rebuild"] = call(lambda: HookResult(reason="mine"))
    out["HookResult required"] = info.is_required()
    info.default = kept
    HookResult.model_rebuild(force=True)
    out["HookResult after setting back"] = call(lambda: HookResult())
    factory_info = HookResult.model_fields["modifications"]
    factory_kept = factory_info.default_factory
    factory_info.default_factory = lambda: {"k": 1}
    HookResult.model_rebuild(force=True)
    out["HookResult factory after the rebuild"] = call(lambda: [HookResult().modifications, HookResult().modifications is HookResult().modifications])
    factory_info.default_factory = factory_kept
    HookResult.model_rebuild(force=True)
    out["HookResult factory after setting back"] = call(lambda: HookResult().modifications)
    out["Message still builds"] = call(lambda: Message(role=MessageRole.user, content_blocks=[TextBlock(text="x")]).role)
    return out


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True))
