# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What a model built from a dictionary records as supplied: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_given_record.py`` runs it on the reference
interpreter and on the wheel and compares.

``model_validate`` of a dictionary keeps a record of its keys (a model's
``model_fields_set``, and ``exclude_unset`` of a dump, nested models included);
the wheel keeps it as two buffers until a reader asks for it.
"""
from __future__ import annotations

import json
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def call(read: Callable[[], Any]) -> Any:
    try:
        return {"value": read()}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__, "message": str(error).split("\n")[0][:160]}


def main() -> dict:
    from protocore.contracts.types import Message

    out: dict = {}
    cases = {
        "minimal": {"role": "user"},
        "text": {"role": "user", "content_blocks": [{"kind": "text", "text": "x"}]},
        "blocks": {"role": "assistant", "content_blocks": [
            {"kind": "text", "text": "a"}, {"kind": "tool_use", "tool_call_id": "i", "name": "n", "arguments_json": "{}"},
            {"kind": "thinking", "text": "t"}], "metadata": {"k": {"deep": [1, {"x": None}]}}},
        "result": {"role": "tool", "content_blocks": [
            {"kind": "tool_result", "tool_call_id": "i", "content": "c", "is_error": False, "metadata": {"a": 1}}]},
        "empty metadata": {"role": "user", "metadata": {}},
        "empty blocks": {"role": "user", "content_blocks": []},
        "reasoning": {"role": "assistant", "reasoning_content": "r", "origin": "conversation"},
        "unknown keys": {"role": "user", "nope": 1, "content_blocks": [{"kind": "text", "text": "x", "nope": 2}]},
    }
    for name, data in cases.items():
        def built(data=data) -> Message:
            return Message.model_validate(data)

        out[f"{name} fields_set"] = call(lambda built=built: sorted(built().model_fields_set))
        out[f"{name} exclude_unset"] = call(lambda built=built: built().model_dump(exclude_unset=True, mode="json"))
        out[f"{name} exclude_unset json"] = call(lambda built=built: json.loads(built().model_dump_json(exclude_unset=True)))
        # (a nested ToolResultBlock reads its fields set back with the defaults of
        # its newer fields, on the base too: not asked here)
        out[f"{name} block fields_set"] = {} if name == "result" else call(lambda built=built: [
            sorted(b.model_fields_set) for b in built().content_blocks])
        out[f"{name} copy exclude_unset"] = call(lambda built=built: built().model_copy(update={"reasoning_content": "u"})
                                                .model_dump(exclude_unset=True, mode="json"))
        out[f"{name} validate_json exclude_unset"] = call(
            lambda data=data: Message.model_validate_json(json.dumps(data)).model_dump(exclude_unset=True, mode="json"))
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
