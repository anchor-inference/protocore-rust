# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A Python subclass of a native model that declares fields of its own.

The native class keeps its own fields; the subclass's fields are validated by
a Pydantic model of just those fields (``__protocore_fields__``) and held in
the instance dictionary, where the native base finds them: its equality, hash
and copies read the whole dictionary, and a copy is made as the instance's own
class. Dumps and the schema put them after the native ones, in the order
Pydantic gives them: the parent's, then the subclass's.
"""
from __future__ import annotations

import collections.abc
import inspect
import sys
import typing
from typing import Any


def _own_annotations(cls: type) -> dict[str, Any]:
    """The annotations ``cls``'s own body states, a name unresolved as its text.

    Up to 3.13 the body leaves them in the class dictionary; from 3.14 on
    (PEP 649) it leaves the function that evaluates them, which
    ``annotationlib`` calls.
    """
    if sys.version_info < (3, 14):
        return dict(cls.__dict__.get("__annotations__", {}))
    import annotationlib

    stated = annotationlib.get_annotations(cls, format=annotationlib.Format.FORWARDREF)
    return {name: hint.__forward_arg__ if isinstance(hint, annotationlib.ForwardRef) else hint
            for name, hint in stated.items()}


def _defining_locals() -> dict[str, Any]:
    """The local names of the code that is making the class, as Pydantic takes them.

    Pydantic resolves a model's string annotations (``from __future__ import
    annotations``) in its module's globals and the namespace of the frame the
    class statement runs in, so a class made in a function can name the
    function's local types. That frame is the first one outside this module
    and the ``__init_subclass__`` chain of the bases; at a module's top level
    its locals are the globals, and nothing is added.
    """
    frame = sys._getframe(1)
    while frame is not None and (frame.f_globals is globals() or frame.f_code.co_name == "__init_subclass__"):
        frame = frame.f_back
    if frame is None or frame.f_locals is frame.f_globals:
        return {}
    return dict(frame.f_locals)


#: The names a subclass's fields model was made with, while a name its
#: annotations state is not defined yet.
_DEFERRED: dict[type, dict[str, Any]] = {}


def _complete(shadow: type) -> None:
    """Make a fields model not fully defined again with the caller's names, as Pydantic
    rebuilds a model on its first use with the namespace of the frame that uses it."""
    namespace = _DEFERRED.get(shadow)
    if namespace is None or shadow.__pydantic_complete__:
        return
    shadow.model_rebuild(_types_namespace={**namespace, **_defining_locals()}, raise_errors=False)
    if shadow.__pydantic_complete__:
        del _DEFERRED[shadow]


def install(cls: type, native: type) -> None:
    import pydantic
    from pydantic.fields import FieldInfo

    inherited = dict(native.model_fields)
    for base in reversed(cls.__mro__[1:]):
        shadow = base.__dict__.get("__protocore_fields__")
        if shadow is not None:
            inherited.update(shadow.model_fields)
    stated = _own_annotations(cls)
    own = {name: hint for name, hint in stated.items()
           if name not in native.model_fields and not name.startswith("_")
           and typing.get_origin(hint) is not typing.ClassVar and not str(hint).startswith("ClassVar")}
    parents = [base.__dict__["__protocore_fields__"] for base in cls.__mro__[1:]
               if "__protocore_fields__" in base.__dict__]
    if not own and not parents:
        return
    module = __import__(cls.__module__, fromlist=["_"])
    namespace = {**vars(module), **_defining_locals()}
    definitions: dict[str, Any] = {}
    deferred = False
    for name, hint in own.items():
        if isinstance(hint, str):
            try:
                hint = eval(hint, namespace)  # noqa: S307 - the subclass's own annotation
            except NameError:
                # A name defined after the class: Pydantic leaves the model
                # not fully defined, to fail when it is used.
                deferred = True
        default = cls.__dict__.get(name, ...)
        if name in cls.__dict__:
            delattr(cls, name)
        definitions[name] = (hint, default if isinstance(default, FieldInfo) else pydantic.Field(default))
    # Named as the class, so the errors it raises (a refusal of a value, a
    # model not fully defined) name the class, as Pydantic's would.
    shadow = pydantic.create_model(
        cls.__name__, __base__=parents[0] if parents else None, __module__=cls.__module__,
        **definitions)
    if deferred:
        _DEFERRED[shadow] = namespace
        shadow.model_rebuild(_types_namespace=namespace, raise_errors=False)
    cls.__protocore_fields__ = shadow
    _wire(cls, native, shadow)


def _split(shadow: type, data: Any) -> tuple[dict, dict]:
    names = shadow.model_fields
    data = dict(data)
    mine = {k: data.pop(k) for k in list(data) if k in names}
    return mine, data


def _as_mapping(obj: Any) -> Any:
    if isinstance(obj, dict):
        return obj
    if hasattr(obj, "model_dump"):
        return obj.model_dump()
    return obj


def _wire(cls: type, native: type, shadow: type) -> None:
    import json as _json

    import pydantic_core

    def make(kind: type, data: Any) -> Any:
        mine, rest = _split(shadow, _as_mapping(data))
        _complete(shadow)
        extra = shadow(**mine)
        made = native.__new__(kind, **rest)
        held = made.__dict__
        for name in shadow.model_fields:
            held[name] = getattr(extra, name)
        made._protocore_mark_set(list(mine))
        return made

    def model_construct(kind, _fields_set=None, **values):
        mine, rest = _split(shadow, values)
        made = native.__dict__["model_construct"].__get__(None, kind)(
            _fields_set=set(_fields_set) if _fields_set is not None else set(values), **rest)
        extra = shadow.model_construct(**mine)
        held = made.__dict__
        for name in shadow.model_fields:
            if name in mine or hasattr(extra, name):
                held[name] = mine[name] if name in mine else getattr(extra, name)
        return made

    def __new__(kind, /, **data):
        return make(kind, data)

    def refuse(kind, obj, input_type):
        # Pydantic reads a model from a mapping or an instance of it only.
        raise pydantic_core.ValidationError.from_exception_data(
            kind.__name__,
            [{"type": "model_type", "loc": (), "input": obj, "ctx": {"class_name": kind.__name__}}],
            input_type=input_type,
        )

    def model_validate(kind, obj, **_kwargs):
        if isinstance(obj, kind):
            return obj
        if not isinstance(obj, collections.abc.Mapping):
            refuse(kind, obj, "python")
        return make(kind, obj)

    def model_validate_json(kind, json_data, **_kwargs):
        data = _json.loads(json_data)
        if not isinstance(data, collections.abc.Mapping):
            refuse(kind, data, "json")
        return make(kind, data)

    def extra_of(self):
        held = self.__dict__
        values = {name: held[name] for name in shadow.model_fields if name in held}
        given = {name for name in self.model_fields_set if name in shadow.model_fields}
        return shadow.model_construct(_fields_set=given, **values)

    def model_dump(self, *, include=None, exclude=None, **kwargs):
        own = set(shadow.model_fields)
        def part(keys, selector):
            if selector is None:
                return None
            if isinstance(selector, dict):
                return {k: v for k, v in selector.items() if (k in own) == keys}
            return {k for k in selector if (k in own) == keys}
        dumped = native.model_dump(self, include=part(False, include), exclude=part(False, exclude), **kwargs)
        dumped.update(extra_of(self).model_dump(include=part(True, include), exclude=part(True, exclude), **kwargs))
        return dumped

    def model_dump_json(self, *, indent=None, **kwargs):
        dumped = model_dump(self, mode="json", **kwargs)
        return pydantic_core.to_json(dumped, indent=indent).decode()

    def model_json_schema(kind, *args, **kwargs):
        schema = dict(native.model_json_schema(*args, **kwargs))
        more = shadow.model_json_schema(*args, **kwargs)
        schema["title"] = kind.__name__
        # Pydantic describes a model by its own docstring: a subclass without
        # one has no description, whatever its parent says.
        doc = kind.__dict__.get("__doc__")
        if doc:
            schema["description"] = inspect.cleandoc(doc)
        else:
            schema.pop("description", None)
        schema["properties"] = {**schema.get("properties", {}), **more.get("properties", {})}
        required = list(schema.get("required", [])) + list(more.get("required", []))
        if required:
            schema["required"] = required
        if more.get("$defs"):
            schema["$defs"] = {**schema.get("$defs", {}), **more["$defs"]}
        return schema

    cls.__new__ = __new__
    cls.model_validate = classmethod(model_validate)
    cls.model_validate_json = classmethod(model_validate_json)
    cls.model_dump = model_dump
    cls.model_dump_json = model_dump_json
    cls.model_json_schema = classmethod(model_json_schema)
    cls.model_construct = classmethod(model_construct)
    cls.model_fields = {**native.model_fields, **shadow.model_fields}
