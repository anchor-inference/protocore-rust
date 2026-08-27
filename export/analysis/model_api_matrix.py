# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Print what every model class says about itself, in one stable form.

A caller reads the class rather than a value of one when it wants the
declaration: the fields, what each is annotated as, which are required, and the
schema of a document of the whole thing. A host renders an HTTP contract from
exactly that, so a class that validates the same values while describing them
differently is a different contract as far as its consumers are concerned.

Run this file under the reference interpreter and under the wheel and diff the
two outputs; every line is one question, and a disagreement is a line.

    <reference python> export/analysis/model_api_matrix.py > a.txt
    <wheel python>     export/analysis/model_api_matrix.py > b.txt
    diff a.txt b.txt

The last section asks the two questions a declaration alone does not answer:
whether a copy takes a model instance in its update, and whether a document
read back out of text is the value that was written.

What is normalised away, and why it is not part of the question: an optional is
printed as ``X | None`` whichever of the two spellings the running interpreter
reprs it with. That is the same type either way, and which spelling appears is
decided by the interpreter, not by the package under test.
"""
from __future__ import annotations

import datetime as dt
import importlib
import json
import pkgutil
import re
import sys

FIXED = dt.datetime(2024, 1, 2, 3, 4, 5, 678901, tzinfo=dt.timezone.utc)

MODEL_API = (
    "model_dump",
    "model_dump_json",
    "model_validate",
    "model_validate_json",
    "model_copy",
    "model_fields",
    "model_json_schema",
)


def model_classes():
    """Every model the package publishes, by qualified name."""
    import protocore

    found: dict[str, type] = {}
    for info in pkgutil.walk_packages(protocore.__path__, "protocore."):
        if "_native" in info.name:
            continue
        try:
            module = importlib.import_module(info.name)
        except Exception:
            continue
        for name in dir(module):
            if name.startswith("_"):
                continue
            value = getattr(module, name)
            if not isinstance(value, type):
                continue
            if not all(hasattr(value, member) for member in MODEL_API):
                continue
            declared = getattr(value, "__module__", "")
            if not declared.startswith("protocore"):
                continue
            found.setdefault(f"{declared}.{value.__name__}", value)
    return sorted(found.items())


OPTIONAL = re.compile(r"typing\.Optional\[(.+)\]")


def norm_type(text: str) -> str:
    """One spelling for an optional, whichever the interpreter reprs it with."""
    match = OPTIONAL.fullmatch(text)
    return f"{match.group(1)} | None" if match else text


def show(value) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=True, default=str)


def declarations() -> None:
    for qual, cls in model_classes():
        try:
            print(f"{qual} schema = {show(cls.model_json_schema())}")
        except Exception as exc:
            print(f"{qual} schema !! {type(exc).__name__}: {str(exc).splitlines()[0]}")
        try:
            fields = cls.model_fields
        except Exception as exc:
            print(f"{qual} fields !! {type(exc).__name__}: {str(exc).splitlines()[0]}")
            continue
        print(f"{qual} fields = {show(list(fields))}")
        for name, info in fields.items():
            for probe in ("annotation", "required", "description", "default", "rebuilt"):
                try:
                    if probe == "annotation":
                        answer = norm_type(repr(info.annotation))
                    elif probe == "required":
                        answer = repr(info.is_required())
                    elif probe == "description":
                        answer = repr(info.description)
                    elif probe == "default":
                        answer = repr(info.default)
                    else:
                        answer = norm_type(repr(info.rebuild_annotation()))
                except Exception as exc:
                    answer = f"!! {type(exc).__name__}: {str(exc).splitlines()[0]}"
                print(f"{qual}.{name} {probe} = {answer}")


def rebuilds():
    """The cases a declaration does not cover, written out one by one."""
    from protocore.contracts import llm as L
    from protocore.contracts import types as T
    from protocore.contracts import verification as V

    text = T.TextBlock(text="a")
    use = T.ToolUseBlock(tool_call_id="c1", name="n", arguments_json="{}")
    message = T.Message(role="assistant", content_blocks=[text], created_at=FIXED)
    origin = V.RunTreeOrigin(run_id="r", root_run_id="r", depth=0)

    yield ("message update blocks",
           lambda: message.model_copy(update={"content_blocks": [use]}))
    yield ("message update block list",
           lambda: message.model_copy(update={"content_blocks": [text, use]}))
    yield ("message update scalar",
           lambda: message.model_copy(update={"reasoning_content": "why"}))
    yield ("message update mapping",
           lambda: message.model_copy(update={"metadata": {"a": 1}}))
    yield ("tool result update evidence",
           lambda: T.ToolResult(tool_call_id="c", content="r").model_copy(
               update={"content": "r2"}))
    yield ("precondition update",
           lambda: T.ToolPrecondition(tool="t").model_copy(update={"calls": 3}))
    yield ("response update message",
           lambda: L.LLMResponse(message=message, stop_reason="end_turn").model_copy(
               update={"stop_reason": "max_tokens"}))
    yield ("record update origin",
           lambda: V.EvidenceRecord(
               record_id="e", origin=origin, producer_id="p", producer_revision="1",
               subject_id="s", subject_reference="ref", digest="d",
               observed_at=FIXED).model_copy(update={"origin": origin}))
    yield ("message from text",
           lambda: T.Message.model_validate_json(message.model_dump_json()))
    yield ("use block from text",
           lambda: T.ToolUseBlock.model_validate_json(use.model_dump_json()))
    yield ("precondition from text",
           lambda: T.ToolPrecondition.model_validate_json('{"tool":"t","calls":2}'))
    yield ("request from text",
           lambda: L.LLMRequest.model_validate_json(
               L.LLMRequest(model="m", messages=[message]).model_dump_json()))


def run() -> None:
    declarations()
    for label, build in rebuilds():
        try:
            built = build()
        except Exception as exc:
            print(f"rebuilt {label} !! {type(exc).__name__}: {str(exc).splitlines()[0]}")
            continue
        try:
            print(f"rebuilt {label} = {show(built.model_dump(mode='json'))}")
        except Exception as exc:
            print(f"rebuilt {label} dump !! {type(exc).__name__}: {exc}")


if __name__ == "__main__":
    sys.exit(run())
