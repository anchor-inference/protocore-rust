# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What Pydantic asks of a native model it finds inside one of its own.

A model written in Python meets a native one in three places: as the type of
one of its fields, as a value in a field it types ``Any`` (``dict[str, Any]``,
``Event.payload``), and in the JSON schema it writes of itself. Pydantic asks
the class for a core schema (``__get_pydantic_core_schema__``), the value for
its serializer (``__pydantic_serializer__``), and the class for its JSON
schema (``__get_pydantic_json_schema__``); this module answers all three.

* A value is checked by being an instance of the class, or read with the
  class's ``model_validate``.
* A dump is the instance's own ``model_dump``, given everything the dump of the
  model around it was asked: the part of ``include``/``exclude`` that falls on
  the field, ``mode``, ``by_alias``, ``exclude_unset``/``exclude_defaults``/
  ``exclude_none``, ``round_trip``, ``context`` - as a nested Pydantic model
  takes them.
* The schema is the class's own, in the mode asked for, with each definition it
  names handed to the generator under the reference Pydantic gives the class
  that the definition describes - so it lands in the ``$defs`` of the document
  being written, beside the ones the rest of the document names, and one class
  named twice is one definition.
"""
from __future__ import annotations

import sys
from typing import Any

from pydantic_core import SchemaSerializer
from pydantic_core import core_schema as cs

#: The flags of a dump handed on to a nested one when they are set.
_FLAGS = ("by_alias", "exclude_unset", "exclude_defaults", "exclude_none", "exclude_computed_fields",
          "round_trip", "serialize_as_any")


def _dump(value: Any, info: Any) -> Any:
    options: dict[str, Any] = {"mode": info.mode}
    if info.include is not None:
        options["include"] = info.include
    if info.exclude is not None:
        options["exclude"] = info.exclude
    if info.context is not None:
        options["context"] = info.context
    for name in _FLAGS:
        if getattr(info, name, None):
            options[name] = True
    return value.model_dump(**options)


_SERIALIZATION = cs.plain_serializer_function_ser_schema(_dump, info_arg=True)

#: What a native model answers for ``__pydantic_serializer__``: the serializer
#: Pydantic uses for a value of the class wherever it finds one untyped.
SERIALIZER = SchemaSerializer(cs.any_schema(serialization=_SERIALIZATION))


def _ref(cls: type) -> str:
    try:
        from pydantic._internal._core_utils import get_type_ref
    except ImportError:  # Pydantic 2.14 moved the reference of a class to _type_refs
        from pydantic._internal._type_refs import any_class_type_ref as get_type_ref

    return get_type_ref(cls)


def core_schema(cls: type, source: Any, handler: Any) -> Any:
    def check(value: Any) -> Any:
        return value if isinstance(value, cls) else cls.model_validate(value)

    return cs.no_info_plain_validator_function(check, ref=_ref(cls), serialization=_SERIALIZATION)


def _named(cls: type, name: str) -> type | None:
    """The class a definition named ``name`` in ``cls``'s schema describes."""
    places = [base.__module__ for base in cls.__mro__ if base is not object]
    places.append("protocore.contracts.types")
    for modname in places:
        found = getattr(sys.modules.get(modname), name, None)
        if isinstance(found, type) and found.__name__ == name:
            return found
    for modname, module in list(sys.modules.items()):
        if modname == "protocore" or modname.startswith("protocore."):
            found = getattr(module, name, None)
            if isinstance(found, type) and found.__name__ == name and found.__module__.startswith("protocore"):
                return found
    return None


def _rewrite(node: Any, refs: dict[str, str]) -> Any:
    if isinstance(node, dict):
        out = {}
        for key, item in node.items():
            if key == "$ref" and isinstance(item, str) and item.startswith("#/$defs/") and item[8:] in refs:
                out[key] = refs[item[8:]]
            else:
                out[key] = _rewrite(item, refs)
        return out
    if isinstance(node, list):
        return [_rewrite(item, refs) for item in node]
    return node


def json_schema(cls: type, core_schema: Any, handler: Any) -> Any:
    generator = handler.generate_json_schema
    whole = dict(cls.model_json_schema(mode=handler.mode))
    defs = whole.pop("$defs", {})
    refs: dict[str, str] = {}
    keys: dict[str, Any] = {}
    for name in defs:
        target = _named(cls, name)
        core_ref = _ref(target) if target is not None else f"{cls.__module__}.{name}:0"
        keys[name], reference = generator.get_cache_defs_ref_schema(core_ref)
        refs[name] = reference["$ref"]
    for name, body in defs.items():
        if keys[name] not in generator.definitions:
            generator.definitions[keys[name]] = _rewrite(body, refs)
    return _rewrite(whole, refs)
