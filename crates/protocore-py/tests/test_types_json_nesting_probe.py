# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""How deep a JSON text may nest before ``model_validate_json`` refuses it: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_json_nesting.py`` runs it on the reference
interpreter and on the wheel and compares.

The reference reads the text with ``pydantic_core.from_json``, which stops at
200 levels (``json_invalid``, "recursion limit exceeded"); every model of the
package is asked a document of each shape (array, object, string) at depths on
both sides of the limits of the readers on the way (serde's 128, the
reference's 200, the interpreter's recursion limit) and far past them.
"""
from __future__ import annotations

import importlib
import inspect
import json
import pkgutil
import re
import sys
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

ARRAYS = (1, 100, 127, 128, 129, 150, 199, 200, 201, 202, 250, 990, 1500, 10000, 100000)
OBJECTS = (1, 100, 127, 128, 129, 150, 199, 200, 201, 202, 250, 990, 1500, 10000, 100000)
#: A model every field of which is optional or defaulted reads ``{}``; the others say what is missing.


def answer(call: Any) -> Any:
    try:
        made = call()
    except Exception as error:  # noqa: BLE001 - the answer is the error
        errors = getattr(error, "errors", None)
        if callable(errors):
            lines = []
            for line in errors(include_url=False):
                shown = {key: line[key] for key in ("type", "loc", "msg", "ctx") if key in line}
                shown["input"] = "…" if len(json.dumps(line.get("input", ""), default=repr)) > 120 else line.get("input")
                lines.append(shown)
            text = re.sub(r"0x[0-9a-fA-F]+", "0x", json.dumps(lines, default=repr))
            return {"raised": type(error).__name__, "title": getattr(error, "title", None), "lines": json.loads(text)}
        return {"raised": type(error).__name__, "message": str(error).split("\n")[0][:120]}
    return {"made": type(made).__name__}


def models() -> dict[str, type]:
    import protocore

    found: dict[str, type] = {}
    for info in pkgutil.walk_packages(protocore.__path__, "protocore."):
        try:
            module = importlib.import_module(info.name)
        except Exception:  # noqa: BLE001
            continue
        for name, item in vars(module).items():
            if (inspect.isclass(item) and str(getattr(item, "__module__", "")).startswith("protocore.")
                    and not item.__module__.startswith("protocore._rs")
                    and hasattr(item, "model_fields") and hasattr(item, "model_validate_json")):
                found[f"{item.__module__}.{item.__name__}"] = item
    return found


def documents() -> dict[str, str]:
    docs: dict[str, str] = {}
    for depth in ARRAYS:
        docs[f"array {depth}"] = "[" * depth + "]" * depth
    for depth in OBJECTS:
        docs[f"object {depth}"] = '{"a":' * depth + "1" + "}" * depth
    # Brackets and quotes inside strings are not nesting.
    docs["string of brackets"] = '"' + "[" * 5000 + '"'
    docs["array of a string of brackets"] = '["' + "[{" * 5000 + '"]'
    docs["escaped quote in a string"] = '["\\"' + "[" * 5000 + '"]'
    docs["object with a key of brackets"] = '{"' + "[" * 5000 + '": 1}'
    # A wide integer sends a reader to the interpreter's, which takes any depth.
    for depth in (150, 250, 1500):
        docs[f"array {depth} with a wide integer"] = "[" * depth + "18446744073709551616" + "]" * depth
        docs[f"object {depth} with a wide integer"] = '{"a":' * depth + "18446744073709551616" + "}" * depth
    docs["array 250 with NaN"] = "[" * 250 + "NaN" + "]" * 250
    docs["array 150 with NaN"] = "[" * 150 + "NaN" + "]" * 150
    docs["array 250 broken"] = "[" * 250 + "]" * 249
    docs["array 150 broken"] = "[" * 150 + "]" * 149
    return docs


def main() -> dict:
    out: dict[str, Any] = {}
    docs = documents()
    for key, cls in sorted(models().items()):
        for label, text in docs.items():
            out[f"{key} {label} str"] = answer(lambda cls=cls, text=text: cls.model_validate_json(text))
            out[f"{key} {label} bytes"] = answer(lambda cls=cls, text=text: cls.model_validate_json(text.encode()))
        out[f"{key} array 250 bytearray"] = answer(
            lambda cls=cls: cls.model_validate_json(bytearray(("[" * 250 + "]" * 250).encode())))
    from protocore.contracts.types import Message

    class Plain(Message):
        pass

    class Fields(Message):
        tag: str = "t"

    for cls in (Plain, Fields):
        for label, text in docs.items():
            out[f"subclass {cls.__name__} {label} str"] = answer(lambda cls=cls, text=text: cls.model_validate_json(text))
            out[f"subclass {cls.__name__} {label} bytes"] = answer(
                lambda cls=cls, text=text: cls.model_validate_json(text.encode()))
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
