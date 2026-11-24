# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A subclass that exists when its default is changed and it is rebuilt: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_rebuild_existing_subclass.py`` runs it on the
reference interpreter and on the wheel and compares.

For each family (``LoopConstants``, ``ConstantGroup``, a model with fields of its
own, a model without) a subclass is made, its own ``model_fields[f].default`` is
assigned, and what the class and its parent answer is asked before the rebuild,
after ``model_rebuild(force=True)``, in a subclass of the subclass, and after the
default is set back and rebuilt again.
"""
from __future__ import annotations

import json
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def plain(value: Any) -> Any:
    return value if isinstance(value, (int, float, str, bool, type(None), list, dict)) else repr(value)[:80]


def call(read: Callable[[], Any]) -> dict:
    try:
        return {"value": plain(read())}
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return {"raised": type(error).__name__, "message": str(error).split("\n")[0][:160]}


def family(out: dict, label: str, base: type, make: Callable[[type], Any], field: str, new: Any,
           own: type | None = None, rebuilt: bool = True) -> None:
    """``make(cls)`` builds an instance of ``cls`` from the arguments the family needs;
    ``rebuilt=False`` asks only what the assignment alone changes (a group's rebuild is refused)."""
    sub = own if own is not None else type("Sub", (base,), {"__module__": __name__})
    original = sub.model_fields[field].default

    def read(cls: type) -> Any:
        return getattr(make(cls), field)

    out[f"{label} before"] = call(lambda: read(sub))
    sub.model_fields[field].default = new
    out[f"{label} assigned, not rebuilt"] = call(lambda: read(sub))
    out[f"{label} parent unchanged"] = call(lambda: base.model_fields[field].default)
    out[f"{label} field of its own"] = call(lambda: sub.model_fields[field] is not base.model_fields[field])
    if not rebuilt:
        sub.model_fields[field].default = original
        return
    out[f"{label} rebuild"] = call(lambda: sub.model_rebuild(force=True))
    out[f"{label} after rebuild"] = call(lambda: read(sub))
    out[f"{label} validate after rebuild"] = call(lambda: getattr(sub.model_validate(_input(make, sub)), field))
    out[f"{label} parent"] = call(lambda: read(base))
    out[f"{label} parent field default"] = call(lambda: base.model_fields[field].default)
    out[f"{label} schema default"] = call(lambda: sub.model_json_schema()["properties"][field].get("default"))
    out[f"{label} exclude_defaults new"] = call(lambda: sorted(make(sub).model_dump(exclude_defaults=True)))
    out[f"{label} exclude_defaults given other"] = call(
        lambda: sorted(_with(make, sub, field, original).model_dump(exclude_defaults=True)))
    out[f"{label} model_construct"] = call(lambda: getattr(sub.model_construct(**_input(make, sub)), field))
    deeper = type("Deeper", (sub,), {"__module__": __name__})
    out[f"{label} deeper"] = call(lambda: read(deeper))
    out[f"{label} deeper field default"] = call(lambda: deeper.model_fields[field].default)
    sub.model_fields[field].default = original
    out[f"{label} set back, not rebuilt"] = call(lambda: read(sub))
    out[f"{label} rebuild back"] = call(lambda: sub.model_rebuild(force=True))
    out[f"{label} after rebuild back"] = call(lambda: read(sub))
    out[f"{label} deeper after back"] = call(lambda: read(deeper))


def _input(make: Callable[[type], Any], cls: type) -> dict:
    return dict(make.keywords) if hasattr(make, "keywords") else {}


def _with(make: Callable[[type], Any], cls: type, field: str, value: Any) -> Any:
    keywords = _input(make, cls)
    return cls(**{**keywords, field: value})


def main() -> dict:
    import functools

    from protocore.contracts.config import ConstantGroup
    from protocore.contracts.hooks import HookResult
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import Message

    out: dict = {}

    def build(cls: type, **given: Any) -> Any:
        return cls(**given)

    family(out, "LoopConstants", LoopConstants, functools.partial(build), "max_turns_per_run", 7)
    family(out, "LoopConstants float", LoopConstants, functools.partial(build), "llm_transient_error_retry_backoff_base_seconds", 0.25)

    class Own(LoopConstants):
        knob: int = 3

    family(out, "LoopConstants own field", LoopConstants, functools.partial(build), "max_turns_per_run", 9, own=Own)
    family(out, "ConstantGroup", ConstantGroup, _GroupMaker(), "description", "changed", rebuilt=False)
    family(out, "HookResult", HookResult, _Maker(), "reason", "changed")
    family(out, "Message", Message, _Maker(role="user"), "reasoning_content", "changed")

    class WithField(Message):
        tag: str = "t"

    family(out, "Message own field", Message, _Maker(role="user"), "tag", "changed", own=WithField)
    family(out, "Message own field inherited", Message, _Maker(role="user"), "reasoning_content", "changed", own=type("WithOwn", (Message,), {"__module__": __name__, "__annotations__": {"extra_knob": int}, "extra_knob": 1}))
    return out


class _Maker:
    """``cls(**given)`` as a callable with the keywords the family needs."""

    def __init__(self, **given: Any) -> None:
        self.keywords = given

    def __call__(self, cls: type) -> Any:
        return cls(**self.keywords)


class _GroupMaker(_Maker):
    def __init__(self) -> None:
        super().__init__(key="k", owner="o")


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True))
