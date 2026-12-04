# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What ``model_validate_json`` and ``model_validate_strings`` take: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_validate_json_input.py`` runs it on the reference
interpreter and on the wheel and compares.

Pydantic reads the JSON of ``model_validate_json`` from a ``str``, ``bytes`` or
``bytearray`` and refuses any other object with a ``ValidationError``
(``json_type``); text that is not UTF-8 or not JSON is a ``ValidationError`` too.
Every model of the package is asked, with every kind of input.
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


def answer(call: Any) -> Any:
    try:
        made = call()
    except Exception as error:  # noqa: BLE001 - the answer is the error
        errors = getattr(error, "errors", None)
        if callable(errors):
            lines = [{key: line[key] for key in ("type", "loc", "msg", "input", "ctx") if key in line}
                     for line in errors(include_url=False)]
            text = re.sub(r"0x[0-9a-fA-F]+", "0x", json.dumps(lines, default=repr))
            return {"raised": type(error).__name__, "title": getattr(error, "title", None), "lines": json.loads(text)}
        return {"raised": type(error).__name__, "message": str(error).split("\n")[0][:120]}
    try:
        # A moment is the time of the call, an identifier is made for it.
        dumped = re.sub(r'"\d{4}-\d\d-\d\dT[\d:.]+Z"', '"T"', made.model_dump_json())
        dumped = re.sub(r"[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}", "UUID", dumped)
        return {"made": type(made).__name__, "json": dumped[:300]}
    except Exception as error:  # noqa: BLE001
        return {"made": type(made).__name__, "dump raised": type(error).__name__}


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


#: Documents that some model reads; the others refuse them with lines of their own.
DOCUMENTS = {
    "empty": '{}',
    "message": '{"role": "user", "content": "x"}',
    "text block": '{"text": "t"}',
    "unknown key": '{"zzz": 1}',
    "an array": '[1]',
    "not JSON": '{"a":',
}


#: A str that is not UTF-8: Pydantic refuses it before reading (``string_unicode``).
SURROGATES = {
    "str lone surrogate": '{"role": "user", "content": "\ud800"}',
    "str lone surrogate only": "\udfff",
    "str subclass lone surrogate": type("Text", (str,), {})('{"text": "\ud83d"}'),
}


def forms(text: str) -> dict[str, Any]:
    return {
        "str": text, "bytes": text.encode(), "bytearray": bytearray(text.encode()),
        "memoryview": memoryview(text.encode()), "int": 5, "None": None, "list": [text], "dict": {"a": 1},
    }


def main() -> dict:
    out: dict[str, Any] = {}
    for key, cls in sorted(models().items()):
        if not hasattr(cls, "model_validate_json"):
            continue
        for label, text in DOCUMENTS.items():
            for form, value in forms(text).items():
                out[f"{key} {label} {form}"] = answer(lambda cls=cls, value=value: cls.model_validate_json(value))
        for form, value in {"bytes not UTF-8": b'{"a": "\xff"}', "bytes with a BOM": b'\xef\xbb\xbf{}',
                            "bytearray not UTF-8": bytearray(b'\xff\xfe'), **SURROGATES}.items():
            out[f"{key} {form}"] = answer(lambda cls=cls, value=value: cls.model_validate_json(value))
        for label, value in {"dict": json.loads(DOCUMENTS["message"]), "str": DOCUMENTS["message"],
                             "bytes": DOCUMENTS["message"].encode(), "None": None, "list": [1]}.items():
            out[f"{key} strings {label}"] = answer(lambda cls=cls, value=value: cls.model_validate_strings(value))
    out.update(subclasses())
    out.update(deep_documents())
    return out


def short(call: Any) -> Any:
    """``answer`` of a call whose text is long: the lines without the ``input`` they echo."""
    found = answer(call)
    for line in found.get("lines", []):
        line["input"] = "…" if len(json.dumps(line.get("input", ""), default=repr)) > 200 else line.get("input")
    return found


def deep_documents() -> dict[str, Any]:
    """Documents nested deeper than the reader of the reference accepts (200), and far deeper than the
    interpreter's recursion limit, of every kind of subclass: the reference refuses them with a
    ``ValidationError`` (``json_invalid``, 'recursion limit exceeded'); ``json.loads`` raised a ``RecursionError``
    or read what the reference refuses."""
    from protocore.contracts.types import Message

    class Plain(Message):
        pass

    class Fields(Message):
        tag: str = "t"

    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    class MineFields(Message):
        tag: str = "t"

        def __init__(self, **data):
            super().__init__(**data)

    documents = {"100000 arrays": "[" * 100000, "100000 objects": '{"a":' * 100000}
    for depth in (150, 199, 200, 201, 250, 500, 900, 2000):
        # A document of objects, the kind a subclass with an __init__ of its own reads (a list is refused for
        # being no object, whichever way it nests); from 200 on the reference's reader gives up.
        documents[f"object {depth} deep"] = '{"a":' * depth + "1" + "}" * depth
    for depth in (200, 201, 250, 500, 900, 2000):
        documents[f"metadata of objects {depth} deep"] = ('{"role": "user", "metadata": ' + '{"a":' * depth + "1"
                                                          + "}" * depth + "}")
        documents[f"metadata of arrays {depth} deep"] = ('{"role": "user", "metadata": {"a": ' + "[" * depth
                                                         + "]" * depth + "}}")
    out: dict[str, Any] = {}
    for cls in (Plain, Fields, Mine, MineFields):
        for label, text in documents.items():
            for form, value in {"str": text, "bytes": text.encode()}.items():
                out[f"deep {cls.__name__} {label} {form}"] = short(lambda cls=cls, value=value: cls.model_validate_json(value))
    # A str with a lone surrogate, of the class that has both an __init__ and fields of its own.
    for form, value in SURROGATES.items():
        out[f"deep MineFields {form}"] = short(lambda value=value: MineFields.model_validate_json(value))
    return out


def subclasses() -> dict[str, Any]:
    """The same of a subclass of a native model: one with no field of its own, one with fields, one with
    a validator and one with an ``__init__``."""
    from pydantic import field_validator

    from protocore.contracts.types import Message

    class Plain(Message):
        pass

    class Fields(Message):
        tag: str = "t"

    class Checked(Message):
        tag: str = "t"

        @field_validator("tag")
        @classmethod
        def _tag(cls, value: Any) -> Any:
            return value

    class Mine(Message):
        def __init__(self, **data):
            super().__init__(**data)

    out: dict[str, Any] = {}
    # A subclass with fields of its own reads the JSON in Python first (``model/subclass.py``).
    for cls in (Plain, Fields, Checked, Mine):
        for form, value in SURROGATES.items():
            out[f"subclass {cls.__name__} {form}"] = answer(lambda cls=cls, value=value: cls.model_validate_json(value))
    for cls in (Plain, Fields, Checked, Mine):
        for label, text in {"message": '{"role": "user", "content": "x", "tag": "q"}', "not JSON": '{"a":',
                            "array": '[1]', "missing": '{}'}.items():
            for form, value in forms(text).items():
                out[f"subclass {cls.__name__} {label} {form}"] = answer(
                    lambda cls=cls, value=value: cls.model_validate_json(value))
        for form, value in {"bytes not UTF-8": b'{"a": "\xff"}', "bytes with a BOM": b'\xef\xbb\xbf{}',
                            "UTF-16": '{"role": "user"}'.encode("utf-16")}.items():
            out[f"subclass {cls.__name__} {form}"] = answer(lambda cls=cls, value=value: cls.model_validate_json(value))
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True, default=repr))
