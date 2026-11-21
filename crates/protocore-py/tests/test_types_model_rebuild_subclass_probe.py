# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A default changed by ``model_rebuild``, its subclasses and ``exclude_defaults``: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_model_rebuild_subclass.py`` runs it on the
reference interpreter and on the wheel and compares.

A host's fixture changes ``LoopConstants.model_fields[f].default`` (or a
model's) and rebuilds the class. Pydantic copies a parent's ``FieldInfo``
into a subclass when the subclass is made, so a subclass made before the
change keeps the old default, one made after it (rebuilt or not) takes the
new one, and setting the parent back does not reach it. A dump with
``exclude_defaults=True`` measures each field against the default the class
has now. ``QueryEngineConfig`` builds its ``rc`` with ``LoopConstants()``.
"""
from __future__ import annotations

import json
import sys
from typing import Any, Callable

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def plain(value: Any) -> Any:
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


def _subclass_answers(out: dict, label: str, cls: type, field: str, given: Any, other: Any) -> None:
    out[f"{label}()"] = call(lambda: getattr(cls(), field))
    out[f"{label} model_validate"] = call(lambda: getattr(cls.model_validate({}), field))
    out[f"{label} model_validate_json"] = call(lambda: getattr(cls.model_validate_json("{}"), field))
    out[f"{label} model_construct"] = call(lambda: getattr(cls.model_construct(), field))
    out[f"{label} field default"] = call(lambda: cls.model_fields[field].default)
    out[f"{label} field of its own"] = call(lambda: cls.model_fields[field] is not cls.__mro__[1].model_fields[field])
    out[f"{label} schema default"] = call(lambda: cls.model_json_schema()["properties"][field].get("default"))
    out[f"{label} exclude_defaults"] = call(lambda: cls().model_dump(exclude_defaults=True))
    out[f"{label} exclude_defaults given"] = call(lambda: cls(**{field: given}).model_dump(exclude_defaults=True))
    out[f"{label} exclude_defaults other"] = call(lambda: cls(**{field: other}).model_dump(exclude_defaults=True))
    out[f"{label} json exclude_defaults other"] = call(
        lambda: cls(**{field: other}).model_dump_json(exclude_defaults=True))


def ask() -> dict:
    from protocore.contracts.hooks import HookResult
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.runtime.query_engine import QueryEngineConfig

    out: dict = {}
    name = "llm_transient_error_retry_backoff_base_seconds"

    def config() -> Any:
        return QueryEngineConfig(run_id="r", tenant_id="t", account_id="t", session_id="s", model_name="m")

    # LoopConstants: one subclass made and used before the change, one made
    # after the change but before the rebuild, two after the rebuild.
    class Early(LoopConstants):
        pass

    out["Early() before"] = call(lambda: getattr(Early(), name))
    field = LoopConstants.model_fields[name]
    original = field.default
    field.default = 0.25

    class Changed(LoopConstants):
        pass

    out["LoopConstants rebuilt"] = call(lambda: LoopConstants.model_rebuild(force=True))

    class Late(LoopConstants):
        pass

    class LateWithField(LoopConstants):
        knob: int = 3

    for label, cls in (("Early", Early), ("Changed", Changed), ("Late", Late), ("LateWithField", LateWithField)):
        _subclass_answers(out, label, cls, name, 0.25, 1.5)
    out["LoopConstants()"] = call(lambda: getattr(LoopConstants(), name))
    out["LoopConstants exclude_defaults"] = call(lambda: LoopConstants().model_dump(exclude_defaults=True))
    out["LoopConstants exclude_defaults catalog value"] = call(
        lambda: LoopConstants(**{name: original}).model_dump(exclude_defaults=True))
    out["LoopConstants exclude_defaults new value"] = call(
        lambda: LoopConstants(**{name: 0.25}).model_dump(exclude_defaults=True))
    out["LoopConstants json exclude_defaults"] = call(lambda: LoopConstants().model_dump_json(exclude_defaults=True))
    out["LoopConstants json exclude_defaults catalog value"] = call(
        lambda: LoopConstants(**{name: original}).model_dump_json(exclude_defaults=True))
    out["QueryEngineConfig() rc"] = call(lambda: getattr(config().rc, name))
    out["QueryEngineConfig() rc fields set"] = call(lambda: sorted(config().rc.model_fields_set))
    out["QueryEngineConfig() rc exclude_defaults"] = call(lambda: config().rc.model_dump(exclude_defaults=True))
    field.default = original
    out["LoopConstants set back"] = call(lambda: LoopConstants.model_rebuild(force=True))
    out["LoopConstants() back"] = call(lambda: getattr(LoopConstants(), name))
    out["Late() back"] = call(lambda: getattr(Late(), name))
    out["Late field back"] = call(lambda: Late.model_fields[name].default)
    out["QueryEngineConfig() rc back"] = call(lambda: getattr(config().rc, name))
    out["LoopConstants exclude_defaults back"] = call(lambda: LoopConstants().model_dump(exclude_defaults=True))

    # A model of the model base: a value default, then a factory.
    class EarlyHook(HookResult):
        pass

    info = HookResult.model_fields["reason"]
    kept = info.default
    info.default = "changed"

    class ChangedHook(HookResult):
        pass

    out["HookResult rebuilt"] = call(lambda: HookResult.model_rebuild(force=True))

    class LateHook(HookResult):
        pass

    class LateHookWithField(HookResult):
        tag: str = "t"

    class Deeper(LateHook):
        pass

    for label, cls in (("EarlyHook", EarlyHook), ("ChangedHook", ChangedHook), ("LateHook", LateHook),
                       ("LateHookWithField", LateHookWithField), ("Deeper", Deeper)):
        _subclass_answers(out, label, cls, "reason", "changed", None)
    out["HookResult exclude_defaults"] = call(lambda: HookResult().model_dump(exclude_defaults=True))
    out["HookResult exclude_defaults catalog value"] = call(
        lambda: HookResult(reason=kept).model_dump(exclude_defaults=True))
    out["HookResult exclude_defaults None"] = call(lambda: HookResult(reason=None).model_dump(exclude_defaults=True))
    out["HookResult json exclude_defaults catalog value"] = call(
        lambda: HookResult(reason=kept).model_dump_json(exclude_defaults=True))
    out["HookResult exclude_defaults with other options"] = call(
        lambda: HookResult(reason=kept).model_dump(exclude_defaults=True, exclude={"action"}, mode="json"))
    info.default = kept
    HookResult.model_rebuild(force=True)
    out["LateHook() back"] = call(lambda: LateHook().reason)
    out["Deeper() back"] = call(lambda: Deeper().reason)
    out["LateHook rebuilt itself"] = call(lambda: LateHook.model_rebuild(force=True))
    out["LateHook() after its rebuild"] = call(lambda: LateHook().reason)
    out["EarlyHook() back"] = call(lambda: EarlyHook().reason)

    factory_info = HookResult.model_fields["modifications"]
    factory_kept = factory_info.default_factory
    factory_info.default_factory = lambda: {"k": 1}
    HookResult.model_rebuild(force=True)

    class FactoryHook(HookResult):
        pass

    out["HookResult factory exclude_defaults"] = call(lambda: HookResult().model_dump(exclude_defaults=True))
    out["HookResult factory exclude_defaults empty"] = call(
        lambda: HookResult(modifications={}).model_dump(exclude_defaults=True))
    out["FactoryHook()"] = call(lambda: FactoryHook().modifications)
    out["FactoryHook exclude_defaults empty"] = call(
        lambda: FactoryHook(modifications={}).model_dump(exclude_defaults=True))
    factory_info.default_factory = factory_kept
    HookResult.model_rebuild(force=True)
    out["HookResult factory back"] = call(lambda: HookResult().modifications)
    out["FactoryHook() back"] = call(lambda: FactoryHook().modifications)

    # A default that is a member of an enumeration, measured as the dump
    # writes it.
    from protocore.contracts.types import BlockVisibility, TextBlock

    shown = TextBlock.model_fields["visibility"]
    shown_kept = shown.default
    shown.default = BlockVisibility.HIDDEN
    TextBlock.model_rebuild(force=True)
    out["TextBlock()"] = call(lambda: TextBlock(text="x").visibility)
    out["TextBlock exclude_defaults"] = call(lambda: TextBlock(text="x").model_dump(exclude_defaults=True))
    out["TextBlock exclude_defaults public"] = call(
        lambda: TextBlock(text="x", visibility=BlockVisibility.PUBLIC).model_dump(exclude_defaults=True))
    out["TextBlock json exclude_defaults public"] = call(
        lambda: TextBlock(text="x", visibility=BlockVisibility.PUBLIC).model_dump_json(exclude_defaults=True))
    out["TextBlock exclude_defaults json mode"] = call(
        lambda: TextBlock(text="x").model_dump(exclude_defaults=True, mode="json"))
    shown.default = shown_kept
    TextBlock.model_rebuild(force=True)
    out["TextBlock exclude_defaults back"] = call(lambda: TextBlock(text="x").model_dump(exclude_defaults=True))
    return out


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True))
