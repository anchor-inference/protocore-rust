# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A model with a field that holds more than data beside one that holds a big integer: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_beyond_data.py`` runs it on the reference
interpreter and on the wheel and compares.

``ToolResult`` (``metadata``, ``ui_payload``: the model keeps the second as the
caller's object) and ``MemoryWriteVerdict`` (``metadata``, ``result_metadata``:
both) hold two ``dict[str, Any]`` fields; a
dictionary of one may hold an integer past 64 bits, the other a set, bytes, a
tuple, a non-finite float or an object JSON cannot write.
"""
from __future__ import annotations

import json
import re
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

BIG = 2**70


def answer(read: Callable[[], Any]) -> Any:
    try:
        value = read()
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__}
    return {"value": _plain(value)}


def _plain(value: Any) -> Any:
    if isinstance(value, bool) or value is None or isinstance(value, str):
        return value
    if isinstance(value, int):
        return f"int:{value}"
    if isinstance(value, float):
        return f"float:{value!r}"
    if isinstance(value, dict):
        return {str(k): _plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [type(value).__name__, *[_plain(v) for v in value]]
    if isinstance(value, (set, frozenset)):
        return ["set", *sorted(repr(v) for v in value)]
    return re.sub(r"0x[0-9a-fA-F]+", "0x", repr(value))[:100]


class Opaque:
    def __repr__(self) -> str:
        return "Opaque()"


KINDS: dict[str, Any] = {
    "set": {"s": {1, 2}},
    "bytes": {"b": b"ab"},
    "tuple": {"t": (1, (2, 3))},
    "nan": {"f": float("nan"), "i": float("inf")},
    "text": {"u": "caf\u00e9 \u2603 \U0001f600"},
    "opaque": {"o": Opaque()},
    "nested": {"deep": {"s": {3}, "n": [1, {"k": (4,)}]}},
}


def main() -> dict:
    from protocore.contracts.memory import MemoryWriteVerdict
    from protocore.contracts.types import ToolResult

    big = {"n": BIG, "list": [BIG, -BIG, 1], "nest": {"k": 2**64}, "edge": 2**63, "text": "x"}
    out: dict = {}

    def results(first: dict, second: dict) -> Any:
        return ToolResult(tool_call_id="c", content="x", metadata=first, ui_payload=second)

    def verdicts(first: dict, second: dict) -> Any:
        return MemoryWriteVerdict(metadata=first, result_metadata=second)

    kinds = {"ToolResult": results, "MemoryWriteVerdict": verdicts}
    for model, make in kinds.items():
        for kind, other in KINDS.items():
            orders = (("big first", (big, other)), ("big second", (other, big)))
            # ``ToolResult.metadata`` is data only on the wheel; its ``ui_payload`` is the caller's.
            for order, (first, second) in orders[: 1 if model == "ToolResult" else 2]:
                case = f"{model}: {order}, {kind}"
                try:
                    inst = make(dict(first), dict(second))
                except Exception as error:  # noqa: BLE001
                    out[f"{case}: make"] = {"raised": type(error).__name__}
                    continue
                if model == "MemoryWriteVerdict":
                    out[f"{case}: dump"] = answer(lambda: inst.model_dump(exclude={"created_at"}))
                    out[f"{case}: dump json mode"] = answer(lambda: inst.model_dump(mode="json"))
                out[f"{case}: dump_json"] = answer(lambda: inst.model_dump_json())
        # the text rounds, on one model: every writer option
        inst = make(dict(big), dict(KINDS["set"]))
        out[f"{model}: dump_json indent"] = answer(lambda: inst.model_dump_json(indent=2))
        out[f"{model}: dump_json ascii"] = answer(lambda: inst.model_dump_json(ensure_ascii=True))
        out[f"{model}: dump_json exclude_unset"] = answer(lambda: inst.model_dump_json(exclude_unset=True))
        out[f"{model}: dump_json exclude"] = answer(lambda: inst.model_dump_json(exclude={"content"}))
        inst = make(dict(big), {"u": "caf\u00e9 \u2603 \U0001f600", "s": {1}})
        out[f"{model}: dump_json ascii text"] = answer(lambda: inst.model_dump_json(ensure_ascii=True))
        out[f"{model}: dump_json indent ascii text"] = answer(lambda: inst.model_dump_json(indent=4, ensure_ascii=True))
        inst = make(dict(big), dict(big))
        out[f"{model}: two bigs dump_json"] = answer(lambda: inst.model_dump_json())
        out[f"{model}: round trip"] = answer(lambda: type(inst).model_validate_json(inst.model_dump_json()).model_dump())

    # a model whose ``payload`` the wheel holds as the caller's object (a host field)
    from protocore.runtime.events.envelope import EventType, TurnEvent

    def event(payload: dict) -> Any:
        return TurnEvent(id="e", type=EventType.MESSAGE_START, run_id="r", payload=payload, server_ts_ms=7)

    for kind, other in KINDS.items():
        if kind == "bytes":  # a host payload writes bytes as base64 (not a text round trip)
            continue
        inst = event({**big, **other})
        out[f"TurnEvent: {kind}: dump"] = answer(lambda: inst.model_dump())
        out[f"TurnEvent: {kind}: dump_json"] = answer(lambda: inst.model_dump_json())
        out[f"TurnEvent: {kind}: dump_json indent"] = answer(lambda: inst.model_dump_json(indent=2))
        out[f"TurnEvent: {kind}: dump_json ascii"] = answer(lambda: inst.model_dump_json(ensure_ascii=True))
    inst = event(dict(big))
    out["TurnEvent: big: dump_json"] = answer(lambda: inst.model_dump_json())
    out["TurnEvent: big: dump_json exclude"] = answer(lambda: inst.model_dump_json(exclude={"id"}))
    out["TurnEvent: big: dump"] = answer(lambda: inst.model_dump())
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
