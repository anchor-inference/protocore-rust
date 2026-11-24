# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A default a rebuild changed, measured by ``exclude_defaults`` of the model dumped and of a model nested in it: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_defaults_nested.py`` runs it on the reference
interpreter and on the wheel and compares.

Pydantic embeds a nested model's schema in the schema of the model that holds
it when that model is made (or rebuilt), so a rebuild of the nested class is
seen by the container only once the container is rebuilt too, and a Python
subclass made afterwards is made with the nested defaults as they are then.
The host fields (``ToolContext.run_state``) are compared as objects with the
default the dumped class states: its own copy of the field, not the native
class's.
"""
from __future__ import annotations

import json
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

def plain(value: Any) -> Any:
    if type(value).__name__ == "RunScopedState":
        return "<RunScopedState>"
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    return repr(value)


def call(read: Callable[[], Any]) -> dict:
    try:
        return {"value": plain(read())}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__, "message": str(error).split("\n")[0]}


def main() -> dict:
    from protocore.contracts.llm import LLMResponse
    from protocore.contracts.run_state import RunScopedState
    from protocore.contracts.tools import ToolContext
    from protocore.contracts.types import BlockVisibility, Message, MessageRole, TextBlock

    out: dict = {}
    skip = {"created_at"}

    def message(**fields: Any) -> Message:
        return Message(role=MessageRole.assistant, content_blocks=[TextBlock(text="x")], **fields)

    def response(**fields: Any) -> LLMResponse:
        return LLMResponse(message=message(**fields), stop_reason="end_turn")

    def dump(model: Any) -> Any:
        return model.model_dump(exclude_defaults=True, exclude={"message": skip} if isinstance(model, LLMResponse) else skip)

    # -- a default of a nested model's class, as the container's schema holds it
    held = response(reasoning_content=None)
    out["nested before"] = call(lambda: dump(held))
    Message.model_fields["reasoning_content"].default = "zz"
    out["nested assigned only"] = call(lambda: dump(held))
    Message.model_rebuild(force=True)
    out["nested after the nested rebuild"] = call(lambda: dump(held))
    out["nested after the nested rebuild, shown"] = call(lambda: dump(response(reasoning_content="zz")))
    out["nested class default"] = call(lambda: Message(role="assistant", content="x").reasoning_content)
    out["message itself"] = call(lambda: dump(message(reasoning_content="zz")))
    out["message itself, catalog value"] = call(lambda: dump(message(reasoning_content=None)))

    class Late(LLMResponse):
        extra: int = 0

    LLMResponse.model_rebuild(force=True)
    out["container rebuilt, zz"] = call(lambda: dump(response(reasoning_content="zz")))
    out["container rebuilt, None"] = call(lambda: dump(response(reasoning_content=None)))
    out["container rebuilt, instance held earlier"] = call(lambda: dump(held))
    out["json, container rebuilt"] = call(lambda: response(reasoning_content="zz").model_dump_json(
        exclude_defaults=True, exclude={"message": skip}))
    out["subclass made before the container rebuild"] = call(lambda: Late(
        message=message(reasoning_content="zz"), stop_reason="end_turn").model_dump(
        exclude_defaults=True, exclude={"message": skip}))

    class Later(LLMResponse):
        extra: int = 0

    out["subclass made after the container rebuild"] = call(lambda: Later(
        message=message(reasoning_content="zz"), stop_reason="end_turn").model_dump(
        exclude_defaults=True, exclude={"message": skip}))
    out["subclass made after, None"] = call(lambda: Later(
        message=message(reasoning_content=None), stop_reason="end_turn").model_dump(
        exclude_defaults=True, exclude={"message": skip}))

    Message.model_fields["reasoning_content"].default = None
    Message.model_rebuild(force=True)
    out["nested default back, container not rebuilt"] = call(lambda: dump(response(reasoning_content="zz")))
    LLMResponse.model_rebuild(force=True)
    out["nested default back, container rebuilt"] = call(lambda: dump(response(reasoning_content=None)))

    # -- a block in a message: the same through a list of models
    shown = TextBlock.model_fields["visibility"]
    shown.default = BlockVisibility.HIDDEN
    TextBlock.model_rebuild(force=True)
    out["list item, block rebuilt, message not"] = call(lambda: dump(message()))
    Message.model_rebuild(force=True)
    out["list item, message rebuilt"] = call(lambda: dump(message()))
    shown.default = BlockVisibility.PUBLIC
    TextBlock.model_rebuild(force=True)
    out["list item, back, message not rebuilt"] = call(lambda: dump(message()))

    # -- a host field: the class's own copy of the field states the default
    default = RunScopedState()
    base = {"tenant_id": "t", "run_id": "r", "session_id": "s"}

    class Early(ToolContext):
        extra: int = 0

    def host(cls: type, **given: Any) -> Callable[[], Any]:
        return lambda: cls(**base, **given).model_dump(exclude_defaults=True)

    ToolContext.model_fields["run_state"].default = default
    out["host default assigned, not rebuilt"] = call(lambda: ToolContext(**base).run_state)
    out["host dump, assigned, none given"] = call(host(ToolContext))
    out["host dump, assigned, None given"] = call(host(ToolContext, run_state=None))
    ToolContext.model_rebuild(force=True)
    out["host default rebuilt"] = call(lambda: ToolContext(**base).run_state)
    out["host dump, rebuilt, none given"] = call(host(ToolContext))
    out["host dump, rebuilt, None given"] = call(host(ToolContext, run_state=None))
    out["host dump, rebuilt, the default given"] = call(host(ToolContext, run_state=default))
    out["host dump, rebuilt, an equal object given"] = call(host(ToolContext, run_state=RunScopedState()))

    class AfterRebuild(ToolContext):
        extra: int = 0

    out["host subclass made before the change"] = call(lambda: Early(**base).run_state)
    out["host subclass before, dump none given"] = call(host(Early))
    out["host subclass before, dump None given"] = call(host(Early, run_state=None))
    out["host subclass after the change"] = call(lambda: AfterRebuild(**base).run_state)
    out["host subclass after, dump none given"] = call(host(AfterRebuild))
    out["host subclass after, dump None given"] = call(host(AfterRebuild, run_state=None))
    out["host subclass after, dump default given"] = call(host(AfterRebuild, run_state=default))

    class Plain(ToolContext):
        pass

    out["host plain subclass, default"] = call(lambda: Plain(**base).run_state)
    out["host plain subclass, dump none given"] = call(host(Plain))

    # -- `info.default = None` is a default like any other
    class Nothing(Message):
        extra: int = 0

    info = Nothing.model_fields["reasoning_content"]
    info.default = "z"
    Nothing.model_rebuild(force=True)
    out["default set to text"] = call(lambda: Nothing(role="user", content="x").reasoning_content)
    out["default set to None"] = call(lambda: setattr(info, "default", None))
    out["default set back to None"] = call(lambda: info.default)
    Nothing.model_rebuild(force=True)
    out["default None, constructor"] = call(lambda: Nothing(role="user", content="x").reasoning_content)
    out["default None, dump"] = call(lambda: Nothing(role="user", content="x", reasoning_content="z").model_dump(
        exclude_defaults=True, exclude=skip))
    from protocore.contracts.types import Event

    class Payload(Event):
        pass

    payload = Payload.model_fields["payload"]
    out["factory set to None"] = call(lambda: setattr(payload, "default_factory", None))
    payload.default = {"q": 1}
    Payload.model_rebuild(force=True)
    out["factory set to None, constructor"] = call(lambda: Payload(run_id="r", name="n").payload)
    out["factory set to None, dump"] = call(lambda: Payload(run_id="r", name="n", payload={"q": 1}).model_dump(
        exclude_defaults=True, exclude={"id", "created_at"}))
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
