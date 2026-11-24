# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Pydantic's own model for ``LoopConstants`` and for each Python subclass of it.

The extension's ``LoopConstants`` holds the crate's snapshot; Pydantic is
not in its way on the fast path. Two things need Pydantic itself:

- an input the crate refuses (or cannot hold: an integer past 64 bits, a
  non-finite float) is validated by a Pydantic model with the class's own
  fields, so the error is the one Pydantic raises - its types, locations,
  inputs and contexts - and a value Pydantic accepts is accepted;
- a Python subclass (``class HostConstants(LoopConstants)`` with fields and
  validators of its own) is a Pydantic model in everything a program sees.
  Its body is replayed, as written, onto a Pydantic model whose base is the
  model of its parent, and that model validates, dumps, copies, describes
  and compares; the instance stays the extension's object, carrying the
  snapshot the crate reads and every field value in its dictionary.

The extension loads this file as a module of its own and calls ``install``.
"""

from __future__ import annotations

import sys
import threading
from typing import Any

import pydantic
import pydantic._internal._decorators
import pydantic.fields
from pydantic import BaseModel, ConfigDict, model_validator

#: The extension's class, the native relationship check and the builder of
#: an instance from validated values; set by ``install``.
_NATIVE: Any = None
_RELATIONSHIP_ERROR: Any = None
_FROM_VALUES: Any = None
#: ``model_rebuild(force=True)`` calls so far, and how many there had been
#: when the extension's class's model was made: it is made again after one.
_REBUILDS: Any = None
_BASE_MADE_AT = -1

#: A Python subclass's body as written (everything ``class`` put in its
#: namespace), taken off the class when it is created.
_BODIES: dict[type, dict[str, Any]] = {}
#: The Pydantic model of the extension's class and of each subclass.
_MODELS: dict[type, type[BaseModel]] = {}
#: The keywords a subclass's ``class`` statement passed (Pydantic's config).
_KEYWORDS: dict[type, dict[str, Any]] = {}
#: The local names of the code that made each subclass (``_defining_locals``).
_LOCALS: dict[type, dict[str, Any]] = {}
_LOCK = threading.RLock()

#: Names ``class`` puts in a namespace that are not part of the body.
_NOT_BODY = frozenset({"__module__", "__qualname__", "__dict__", "__weakref__", "__firstlineno__",
                       "__static_attributes__", "__classcell__", "__orig_bases__"})
#: What the replayed class body may not override: the instance protocol the
#: subclass takes from here.
_INSTALLED = ("__new__", "model_validate", "model_validate_json", "model_validate_strings", "model_construct",
              "model_dump", "model_dump_json", "model_copy", "__eq__", "__hash__", "__repr__", "__str__",
              "__copy__", "__deepcopy__", "__reduce__", "model_fields", "model_computed_fields", "model_config",
              "model_json_schema", "model_fields_set", "__get_pydantic_core_schema__",
              "__get_pydantic_json_schema__", "__repr_args__", "__rich_repr__", "__pretty__")


def install(native: type, relationship_error: Any, from_values: Any, rebuilds: Any) -> None:
    global _NATIVE, _RELATIONSHIP_ERROR, _FROM_VALUES, _REBUILDS
    _NATIVE, _RELATIONSHIP_ERROR, _FROM_VALUES, _REBUILDS = native, relationship_error, from_values, rebuilds


def _base_model() -> type[BaseModel]:
    """The reference's ``LoopConstants``: the declared fields (``model_fields``),
    ``frozen=True, extra="forbid"`` and the relationships between fields."""
    fields = dict(_NATIVE.model_fields.items())
    namespace: dict[str, Any] = {
        "__module__": _NATIVE.__module__,
        "__qualname__": _NATIVE.__qualname__,
        "__doc__": _NATIVE.__doc__,
        "__annotations__": {name: info.annotation for name, info in fields.items()},
        "model_config": ConfigDict(frozen=True, extra="forbid"),
    }
    namespace.update(fields)

    def _validate_relationships(self: Any) -> Any:
        message = _RELATIONSHIP_ERROR(self.__dict__)
        if message is not None:
            raise ValueError(message)
        return self

    namespace["_validate_relationships"] = model_validator(mode="after")(_validate_relationships)
    return type(BaseModel)(_NATIVE.__name__, (BaseModel,), namespace)


def _stated_defaults() -> tuple:
    """What the extension's class's fields state as their defaults now: the
    objects themselves, compared by identity."""
    return tuple((info.default, info.default_factory) for info in _NATIVE.model_fields.values())


#: ``_stated_defaults()`` when the extension's class's model was made.
_BASE_STATED: tuple = ()


def _base_of_a_subclass() -> type[BaseModel]:
    """The model a subclass made now is built on: Pydantic copies the parent's
    fields as they stand when the subclass's class statement runs, a default
    assigned and not rebuilt yet included; the extension's class's own model
    stays as its last rebuild made it."""
    model = model_of(_NATIVE)
    if all(a is b for pair_a, pair_b in zip(_stated_defaults(), _BASE_STATED, strict=True)
           for a, b in zip(pair_a, pair_b, strict=True)):
        return model
    return _base_model()


def model_of(cls: type) -> type[BaseModel]:
    """The Pydantic model that answers for ``cls`` (the extension's class or a subclass)."""
    global _BASE_MADE_AT, _BASE_STATED
    with _LOCK:
        if cls is _NATIVE and _BASE_MADE_AT != _REBUILDS():
            # A rebuild changed what the class's fields are made with.
            _MODELS.pop(cls, None)
        model = _MODELS.get(cls)
        if model is not None:
            if not model.__pydantic_complete__ and cls in _LOCALS:
                # Not fully defined when it was made: rebuilt, as Pydantic
                # rebuilds a model on its use, with the names of the frame
                # that uses it.
                module = sys.modules.get(cls.__module__)
                model.model_rebuild(_types_namespace={**(vars(module) if module else {}),
                                                      **_LOCALS[cls], **_defining_locals()},
                                    raise_errors=False)
            return model
        if cls is _NATIVE:
            _BASE_MADE_AT, _BASE_STATED = _REBUILDS(), _stated_defaults()
            model = _base_model()
        else:
            bases = tuple((_base_of_a_subclass() if base is _NATIVE else model_of(base))
                          if isinstance(base, type) and issubclass(base, _NATIVE) else base
                          for base in cls.__bases__)
            namespace = dict(_BODIES[cls])
            namespace["__module__"] = cls.__module__
            namespace["__qualname__"] = cls.__qualname__
            model = type(bases[0])(cls.__name__, bases, namespace, **_KEYWORDS.get(cls, {}))
            module = sys.modules.get(cls.__module__)
            if module is not None:
                # Not fully defined (a name defined after the class) stays
                # so, to fail when the model is used, as Pydantic's would.
                model.model_rebuild(_types_namespace={**vars(module), **_LOCALS.get(cls, {}),
                                                      **_defining_locals()},
                                    raise_errors=False)
        _MODELS[cls] = model
        return model


def rebuild(cls: type, force: bool, raise_errors: bool, types_namespace: Any) -> None:
    """``cls.model_rebuild(...)`` of a subclass: its model is rebuilt from the
    ``FieldInfo`` objects its ``model_fields`` hold now, so a default assigned
    to one is what the class's constructors fill in afterwards."""
    with _LOCK:
        model = _MODELS.get(cls)
    if model is None:
        return
    options: dict[str, Any] = {"force": force, "raise_errors": raise_errors}
    if types_namespace is not None:
        options["_types_namespace"] = types_namespace
    model.model_rebuild(**options)


def validate(cls: type, data: Any, json: bool = False, **kwargs: Any) -> Any:
    """``cls``'s validation of ``data`` by Pydantic, as an instance of ``cls``."""
    model = model_of(cls)
    validated = model.model_validate_json(data, **kwargs) if json else model.model_validate(data, **kwargs)
    return _instance(cls, validated)


def _instance(cls: type, validated: BaseModel) -> Any:
    # The validated model is not kept: its dictionary is handed over as the
    # instance's own rather than copied.
    instance = _FROM_VALUES(cls, validated.__dict__, set(validated.model_fields_set))
    private = getattr(validated, "__pydantic_private__", None)
    if private:
        # Pydantic's private attributes (``PrivateAttr``, what
        # ``model_post_init`` set) live on in the instance dictionary under
        # their own names, where a field never is (a field name has no
        # leading underscore).
        instance.__dict__.update(private)
    return instance


def _fields(self: Any) -> dict[str, Any]:
    """The instance's field values (its dictionary without the private attributes)."""
    if not self.__dict__:
        # The extension writes the fields into the dictionary on first read.
        getattr(self, next(iter(_NATIVE.model_fields)))
    return {name: value for name, value in self.__dict__.items() if not name.startswith("_")}


def _private(self: Any) -> dict[str, Any] | None:
    """Pydantic's ``__pydantic_private__`` of the instance: ``None`` where the class declares none."""
    names = model_of(type(self)).__private_attributes__
    if not names:
        return None
    return {name: self.__dict__[name] for name in names if name in self.__dict__}


def _as_model(self: Any) -> BaseModel:
    """The instance as an instance of its Pydantic model, built as ``model_construct`` builds
    one but without running ``model_post_init`` again: its private attributes are the instance's."""
    model = model_of(type(self))
    built = model.__new__(model)
    object.__setattr__(built, "__dict__", _fields(self))
    object.__setattr__(built, "__pydantic_fields_set__", set(self.model_fields_set))
    object.__setattr__(built, "__pydantic_extra__", None)
    object.__setattr__(built, "__pydantic_private__", _private(self))
    return built


def dump_json(self: Any, **kwargs: Any) -> str:
    """The JSON dump of an instance holding a value the snapshot cannot."""
    return _as_model(self).model_dump_json(**kwargs)


class _ClassAttribute:
    """A class attribute answered by the subclass's model (``model_fields``, ...)."""

    def __init__(self, name: str) -> None:
        self._name = name

    def __get__(self, obj: Any, owner: type) -> Any:
        return getattr(model_of(owner), self._name)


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


def init_subclass(cls: type, **kwargs: Any) -> None:
    """Take a new subclass's body off it and give it the model's protocol."""
    body = {name: value for name, value in vars(cls).items() if name not in _NOT_BODY}
    clashes = sorted(name for name in body if name in _INSTALLED and name != "model_config")
    if clashes:
        raise TypeError(f"{cls.__qualname__} redefines {', '.join(clashes)} of the native "
                        f"{_NATIVE.__name__}; a subclass may declare fields, validators and methods")
    with _LOCK:
        _BODIES[cls] = body
        _KEYWORDS[cls] = kwargs
        _LOCALS[cls] = _defining_locals()
        _MODELS.pop(cls, None)
    # What Pydantic takes off a model class: the field defaults and the
    # validator declarations, which live on in the model.
    # A decorated member (a validator, a serializer, a computed field) is put
    # back as what it wraps, as Pydantic leaves it on a model class: the
    # property of a computed field reads the instance's fields, a validator
    # is the plain function or classmethod. A private attribute's default
    # goes too: the value is the instance's.
    own = {name for name, annotation in _own_annotations(cls).items()
           if "ClassVar" not in str(annotation)}
    for name, value in body.items():
        if isinstance(value, pydantic._internal._decorators.PydanticDescriptorProxy):
            setattr(cls, name, value.wrapped)
        elif name in own or name == "model_config" or isinstance(value, pydantic.fields.ModelPrivateAttr):
            try:
                delattr(cls, name)
            except AttributeError:
                pass
    for name, value in _PROTOCOL.items():
        setattr(cls, name, value)
    # Pydantic's merge of the configuration: the parent's, updated by what
    # the body states, a mapping of the class's own.
    parent = next((base.__dict__["model_config"] for base in cls.__mro__[1:]
                   if "model_config" in base.__dict__), {})
    cls.model_config = {**parent, **(body.get("model_config") or {})}
    # Made now, as Pydantic makes a model when its class statement runs: it
    # takes its parent's fields as they stand at this moment.
    model_of(cls)


def _new(cls: type, /, **data: Any) -> Any:
    return validate(cls, data)


def _model_validate(cls: type, obj: Any, **kwargs: Any) -> Any:
    if isinstance(obj, cls):
        return obj
    return validate(cls, obj, **kwargs)


def _model_validate_json(cls: type, json_data: Any, **kwargs: Any) -> Any:
    return validate(cls, json_data, json=True, **kwargs)


def _model_validate_strings(cls: type, obj: Any, **kwargs: Any) -> Any:
    return _instance(cls, model_of(cls).model_validate_strings(obj, **kwargs))


def _model_construct(cls: type, _fields_set: set[str] | None = None, **values: Any) -> Any:
    return _instance(cls, model_of(cls).model_construct(_fields_set, **values))


def _model_dump(self: Any, **kwargs: Any) -> Any:
    return _as_model(self).model_dump(**kwargs)


def _model_dump_json(self: Any, **kwargs: Any) -> Any:
    return _as_model(self).model_dump_json(**kwargs)


def _model_copy(self: Any, *, update: Any = None, deep: bool = False) -> Any:
    # Pydantic's copy, unvalidated: the dictionary (private attributes
    # included) copied, the update written in, the fields set extended. The
    # extension's own copy does exactly that and writes the update over the
    # snapshot, of the instance's own class.
    return _NATIVE.model_copy(self, update=update, deep=deep)


def _eq(self: Any, other: Any) -> Any:
    if not isinstance(other, _NATIVE):
        return NotImplemented
    return type(self) is type(other) and _private(self) == _private(other) and _fields(self) == _fields(other)


def _hash(self: Any) -> int:
    return hash(type(self)) + hash(tuple(_fields(self).values()))


def _setattr(self: Any, name: str, value: Any) -> None:
    """A private attribute is assigned, as on a frozen Pydantic model; anything else is refused."""
    if name in model_of(type(self)).__private_attributes__:
        self.__dict__[name] = value
        return
    _NATIVE.__setattr__(self, name, value)


def _delattr(self: Any, name: str) -> None:
    if name in model_of(type(self)).__private_attributes__:
        try:
            del self.__dict__[name]
        except KeyError:
            raise AttributeError(name) from None
        return
    # Pydantic refuses to delete a field of a frozen model as it refuses to
    # assign one: the same error, its input None.
    _NATIVE.__setattr__(self, name, None)


def _reduce(self: Any) -> Any:
    """Pickle the instance as Pydantic does: its field values as they are (no
    serializer applied, no computed field), the fields a caller supplied and
    its private attributes; reading it back does not validate it again."""
    return type(self)._model_restore, (_fields(self), set(self.model_fields_set), _private(self) or {})


def _model_restore(cls: type, values: dict[str, Any], fields_set: set[str], private: dict[str, Any]) -> Any:
    instance = _FROM_VALUES(cls, dict(values), set(fields_set))
    instance.__dict__.update(private)
    return instance


class _PrivateView:
    """``__pydantic_private__`` of an instance."""

    def __get__(self, obj: Any, owner: type) -> Any:
        if obj is None:
            return self
        return _private(obj)


def _repr(self: Any) -> str:
    return repr(_as_model(self))


def _str(self: Any) -> str:
    return str(_as_model(self))


def _copy(self: Any) -> Any:
    return _model_copy(self)


def _deepcopy(self: Any, memo: Any = None) -> Any:
    return _model_copy(self, deep=True)


def _model_json_schema(cls: type, *args: Any, **kwargs: Any) -> Any:
    return model_of(cls).model_json_schema(*args, **kwargs)


# Pickle finds a bound classmethod by its function's name, and a reader of
# the class sees the protocol's names: each function is named as installed.
for _name, _function in (("__new__", _new), ("model_validate", _model_validate),
                         ("model_validate_json", _model_validate_json),
                         ("model_validate_strings", _model_validate_strings), ("model_construct", _model_construct),
                         ("model_dump", _model_dump), ("model_dump_json", _model_dump_json),
                         ("model_copy", _model_copy), ("__eq__", _eq), ("__hash__", _hash), ("__repr__", _repr),
                         ("__str__", _str), ("__copy__", _copy), ("__deepcopy__", _deepcopy),
                         ("model_json_schema", _model_json_schema), ("__setattr__", _setattr),
                         ("__delattr__", _delattr), ("__reduce__", _reduce), ("_model_restore", _model_restore)):
    _function.__name__ = _name
    _function.__qualname__ = f"LoopConstants.{_name}"

_PROTOCOL: dict[str, Any] = {
    "__new__": staticmethod(_new),
    "model_validate": classmethod(_model_validate),
    "model_validate_json": classmethod(_model_validate_json),
    "model_validate_strings": classmethod(_model_validate_strings),
    "model_construct": classmethod(_model_construct),
    "model_dump": _model_dump,
    "model_dump_json": _model_dump_json,
    "model_copy": _model_copy,
    "__eq__": _eq,
    "__hash__": _hash,
    "__repr__": _repr,
    "__str__": _str,
    "__copy__": _copy,
    "__deepcopy__": _deepcopy,
    "model_json_schema": classmethod(_model_json_schema),
    "model_fields": _ClassAttribute("model_fields"),
    "model_computed_fields": _ClassAttribute("model_computed_fields"),
    "model_config": _ClassAttribute("model_config"),
    "__setattr__": _setattr,
    "__delattr__": _delattr,
    "__reduce__": _reduce,
    "_model_restore": classmethod(_model_restore),
    "__pydantic_private__": _PrivateView(),
    "__private_attributes__": _ClassAttribute("__private_attributes__"),
}


def core_schema(cls: type) -> Any:
    """A field typed ``cls`` in another model: an instance as it is, anything else
    through ``cls.model_validate``; dumped by the instance's ``model_dump``."""
    from pydantic_core import core_schema as cs

    def check(value: Any) -> Any:
        return value if isinstance(value, cls) else cls.model_validate(value)

    def dump(value: Any, info: Any) -> Any:
        # The options of the dump around it, as a nested Pydantic model takes them.
        options: dict[str, Any] = {"mode": info.mode}
        for name in ("include", "exclude", "context"):
            if getattr(info, name) is not None:
                options[name] = getattr(info, name)
        for name in ("by_alias", "exclude_unset", "exclude_defaults", "exclude_none", "round_trip"):
            if getattr(info, name, None):
                options[name] = True
        return value.model_dump(**options)

    try:
        from pydantic._internal._core_utils import get_type_ref
    except ImportError:  # Pydantic 2.14 moved the reference of a class to _type_refs
        from pydantic._internal._type_refs import any_class_type_ref as get_type_ref

    # A reference of its own, so a schema names the class once among its
    # definitions, as it names a Pydantic model.
    return cs.no_info_plain_validator_function(
        check, ref=get_type_ref(cls), serialization=cs.plain_serializer_function_ser_schema(dump, info_arg=True))


def json_schema(cls: type, handler: Any = None) -> Any:
    """The schema of ``cls``; inside a document a generator writes, the model's
    own schema generated there, so its definitions land in that document."""
    model = model_of(cls)
    if handler is None:
        return model.model_json_schema()
    schema = dict(handler.resolve_ref_schema(handler(model.__pydantic_core_schema__)))
    # The class's own words, which the model answering for it does not carry.
    stated = cls.model_json_schema()
    for key in ("title", "description"):
        if key in stated:
            schema[key] = stated[key]
    return schema


def refused(native: type, data: Any, json: bool) -> Any:
    """The extension's class could not take ``data``: Pydantic's answer for it."""
    return validate(native, data, json=json)
