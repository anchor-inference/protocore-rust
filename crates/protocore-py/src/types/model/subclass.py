# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""A Python subclass of a native model that declares fields of its own.

The native class keeps its own fields; the subclass's fields are validated by
a Pydantic model of just those fields (``__protocore_fields__``) and held in
the instance dictionary, where the native base finds them: its equality, hash
and copies read the whole dictionary, and a copy is made as the instance's own
class. Dumps and the schema put them after the native ones, in the order
Pydantic gives them: the parent's, then the subclass's, then the computed
ones.

The decorators Pydantic reads off a model's body work on such a subclass as
they do on a Pydantic model: ``@field_validator`` and ``@model_validator`` run
around the validation of the input (the native fields' by the native class),
and ``@computed_field`` and ``@model_serializer`` shape its dumps (a
``@field_serializer`` is applied by the native dump itself). A version 1
``@validator`` runs as a field validator; what has no such counterpart here
(``@root_validator``, ``@validator(each_item=True)``) is refused when the
class is made, never ignored.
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
    decorators = _decorators_of(cls, native, own)
    if not own and not parents and decorators is None:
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
    _wire(cls, native, shadow, decorators)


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


def _decorators_of(cls: type, native: type, own: dict[str, Any]) -> Any:
    """The validators, serializers and computed fields ``cls``'s body and its
    Python bases declare, as Pydantic collects them; ``None`` when there are none."""
    from pydantic._internal._decorators import DecoratorInfos
    from pydantic.errors import PydanticUserError

    # The proxies stay in the class body: the native dump reads a
    # @field_serializer from there, and a proxy reads as what it wraps.
    infos = DecoratorInfos.build(cls, replace_wrapped_methods=False)
    if infos.root_validators or any(decorator.info.each_item for decorator in infos.validators.values()):
        raise TypeError(f"{cls.__name__}: @root_validator and @validator(each_item=True) (Pydantic V1) are not "
                        f"supported on a subclass of the native model {native.__name__}; use "
                        "@model_validator and @field_validator")
    if not (infos.field_validators or infos.validators or infos.model_validators
            or infos.model_serializers or infos.computed_fields):
        return None
    names = set(native.model_fields) | set(own)
    for base in cls.__mro__[1:]:
        shadow = base.__dict__.get("__protocore_fields__")
        if shadow is not None:
            names |= set(shadow.model_fields)
    for group in (infos.field_validators, infos.validators, infos.field_serializers):
        for decorator in group.values():
            if not decorator.info.check_fields:
                continue
            for field in decorator.info.fields:
                if field != "*" and field not in names:
                    raise PydanticUserError(
                        f"Decorators defined with incorrect fields: {cls.__module__}.{cls.__qualname__}."
                        f"{decorator.cls_var_name} (use check_fields=False if you're inheriting from the model "
                        "and intended this)",
                        code="decorator-missing-field",
                    )
    cls.__pydantic_decorators__ = infos
    return infos


class _ValidationInfo:
    """What a validator taking ``info`` is handed, as Pydantic's ``ValidationInfo`` reads."""

    __slots__ = ("data", "field_name", "mode", "context", "config")

    def __init__(self, data: dict, field_name: str | None, mode: str) -> None:
        self.data = data
        self.field_name = field_name
        self.mode = mode
        self.context = None
        self.config = None


class _SerializationInfo:
    """What a serializer taking ``info`` is handed, as Pydantic's ``SerializationInfo`` reads."""

    def __init__(self, options: dict, field_name: str | None = None) -> None:
        self.include = options.get("include")
        self.exclude = options.get("exclude")
        self.context = options.get("context")
        self.mode = options.get("mode", "python")
        self.by_alias = options.get("by_alias")
        self.exclude_unset = bool(options.get("exclude_unset"))
        self.exclude_defaults = bool(options.get("exclude_defaults"))
        self.exclude_none = bool(options.get("exclude_none"))
        self.exclude_computed_fields = bool(options.get("exclude_computed_fields"))
        self.round_trip = bool(options.get("round_trip"))
        self.serialize_as_any = bool(options.get("serialize_as_any"))
        self.field_name = field_name

    def mode_is_json(self) -> bool:
        return self.mode == "json"


def _line_error(error: BaseException, loc: tuple, value: Any) -> dict | None:
    """``error`` raised by a validator as the line of a ``ValidationError``
    Pydantic writes for it; ``None`` for an error Pydantic lets through."""
    from pydantic_core import PydanticCustomError

    if isinstance(error, PydanticCustomError):
        return {"type": error, "loc": loc, "input": value}
    if isinstance(error, AssertionError):
        return {"type": "assertion_error", "loc": loc, "input": value, "ctx": {"error": error}}
    if isinstance(error, ValueError):
        return {"type": "value_error", "loc": loc, "input": value, "ctx": {"error": error}}
    return None


_ANY = None


def _any_serializer() -> Any:
    global _ANY
    if _ANY is None:
        from pydantic_core import SchemaSerializer
        from pydantic_core import core_schema as cs

        _ANY = SchemaSerializer(cs.any_schema())
    return _ANY


def _decorated(infos: Any, cls: type, native: type, shadow: type) -> tuple[Any, Any, Any]:
    """The validation steps and the dump step ``infos`` make of the class."""
    import pydantic_core
    from pydantic import TypeAdapter
    from pydantic._internal import _decorators

    def call_validator(decorator: Any, kind: str, args: tuple, info: _ValidationInfo) -> Any:
        func = decorator.func
        takes_info = _decorators.inspect_validator(func, mode=decorator.info.mode, type=kind)
        return func(*args, info) if takes_info else func(*args)

    def fields_of(decorator: Any, present: Any) -> list[str]:
        if "*" in decorator.info.fields:
            return list(present)
        return [field for field in decorator.info.fields if field in present]

    # A version 1 @validator is a field validator of mode "before" or "after"
    # that Pydantic's shim hands (value, info).
    field_validators = [*infos.field_validators.values(), *infos.validators.values()]
    model_validators = list(infos.model_validators.values())

    def before(kind: type, data: Any, mode: str) -> Any:
        """The model's ``before`` validators, then the fields': the input the
        native class and the fields model then read."""
        for decorator in reversed(model_validators):
            if decorator.info.mode == "before":
                data = call_validator(decorator, "model", (data,), _ValidationInfo({}, None, mode))
        if not isinstance(data, dict):
            return data
        data = dict(data)
        errors = []
        for decorator in field_validators:
            if decorator.info.mode not in ("before", "plain", "wrap"):
                continue
            for field in fields_of(decorator, data):
                value = data[field]
                info = _ValidationInfo(dict(data), field, mode)
                args = (value,) if decorator.info.mode != "wrap" else (value, lambda item: item)
                try:
                    data[field] = call_validator(decorator, "field", args, info)
                except (ValueError, AssertionError) as error:
                    line = _line_error(error, (field,), value)
                    errors.append(line)
        if errors:
            raise pydantic_core.ValidationError.from_exception_data(kind.__name__, errors, input_type="python")
        return data

    def after(kind: type, made: Any, mode: str, rebuild: Any) -> Any:
        """The fields' ``after`` validators, then the model's."""
        names = [*native.model_fields, *shadow.model_fields]
        values = {name: getattr(made, name) for name in names}
        changed: dict[str, Any] = {}
        errors = []
        # A default is not validated (Pydantic's validate_default=False).
        given = set(made.model_fields_set)
        for decorator in field_validators:
            if decorator.info.mode != "after":
                continue
            for field in fields_of(decorator, [name for name in values if name in given]):
                value = values[field]
                prior = {name: values[name] for name in names[:names.index(field)]}
                try:
                    new = call_validator(decorator, "field", (value,), _ValidationInfo(prior, field, mode))
                except (ValueError, AssertionError) as error:
                    errors.append(_line_error(error, (field,), value))
                    continue
                if new is not value:
                    values[field] = changed[field] = new
        if errors:
            raise pydantic_core.ValidationError.from_exception_data(kind.__name__, errors, input_type="python")
        if changed:
            made = rebuild(made, changed)
        for decorator in model_validators:
            if decorator.info.mode != "after":
                continue
            try:
                result = call_validator(decorator, "model", (made,), _ValidationInfo(values, None, mode))
            except (ValueError, AssertionError) as error:
                raise pydantic_core.ValidationError.from_exception_data(
                    kind.__name__, [_line_error(error, (), made)], input_type="python") from None
            if isinstance(result, kind):
                made = result
        return made

    def wrapped(kind: type, data: Any, mode: str, build: Any) -> Any:
        """``build`` inside the model's ``wrap`` validators, the first declared outermost."""
        step = build
        for decorator in reversed(model_validators):
            if decorator.info.mode != "wrap":
                continue

            def step(item: Any, inner: Any = step, decorator: Any = decorator) -> Any:
                try:
                    return call_validator(decorator, "model", (item, inner), _ValidationInfo({}, None, mode))
                except (ValueError, AssertionError) as error:
                    raise pydantic_core.ValidationError.from_exception_data(
                        kind.__name__, [_line_error(error, (), item)], input_type="python") from None
        return step(data)

    computed = list(infos.computed_fields.items())
    adapters: dict[str, Any] = {}

    def adapter(name: str, decorator: Any) -> Any:
        if name not in adapters:
            hint = decorator.info.return_type
            from pydantic_core import PydanticUndefined
            adapters[name] = TypeAdapter(Any if hint is PydanticUndefined else hint)
        return adapters[name]

    model_serializer = list(infos.model_serializers.values())[-1] if infos.model_serializers else None

    def selected(name: str, include: Any, exclude: Any) -> tuple[bool, Any, Any]:
        if include is not None and name not in include:
            return False, None, None
        sub_exclude = exclude.get(name) if isinstance(exclude, dict) else None
        if exclude is not None and name in exclude and (not isinstance(exclude, dict) or exclude[name] is True):
            return False, None, None
        sub_include = include.get(name) if isinstance(include, dict) else None
        return True, (None if sub_include is True else sub_include), (None if sub_exclude is True else sub_exclude)

    def dump(self: Any, fields: dict, options: dict) -> Any:
        """``fields``, the dump of the declared fields, with the computed fields
        after them and the serializers applied."""
        mode = options.get("mode", "python")
        include, exclude = options.get("include"), options.get("exclude")
        if computed and not options.get("round_trip") and not options.get("exclude_computed_fields"):
            for name, decorator in computed:
                keep, sub_include, sub_exclude = selected(name, include, exclude)
                if not keep:
                    continue
                value = getattr(self, name)
                if value is None and options.get("exclude_none"):
                    continue
                key = decorator.info.alias if options.get("by_alias") and decorator.info.alias else name
                fields[key] = adapter(name, decorator).dump_python(
                    value, mode=mode, include=sub_include, exclude=sub_exclude,
                    by_alias=options.get("by_alias"), exclude_none=bool(options.get("exclude_none")))
        any_serializer = _any_serializer()
        if model_serializer is None:
            return fields
        func = model_serializer.func
        takes_info = _decorators.inspect_model_serializer(func, model_serializer.info.mode)
        args = (self,)
        if model_serializer.info.mode == "wrap":
            args += (lambda item: fields if item is self else any_serializer.to_python(item, mode=mode),)
        if takes_info:
            args += (_SerializationInfo(options),)
        return any_serializer.to_python(func(*args), mode=mode)

    return (before, after, wrapped), dump


def _wire(cls: type, native: type, shadow: type, infos: Any = None) -> None:
    import json as _json

    import pydantic_core

    steps, decorated_dump = _decorated(infos, cls, native, shadow) if infos is not None else (None, None)

    def build(kind: type, data: Any) -> Any:
        mine, rest = _split(shadow, _as_mapping(data))
        _complete(shadow)
        extra = shadow(**mine)
        made = native.__new__(kind, **rest)
        held = made._protocore_dict()
        for name in shadow.model_fields:
            held[name] = getattr(extra, name)
        made._protocore_mark_set(list(mine))
        return made

    def rebuild(made: Any, changed: dict) -> Any:
        # What an after-validator returned is held as it is, as Pydantic
        # holds it: not validated again.
        return made.model_copy(update=changed)

    def make(kind: type, data: Any, mode: str = "python") -> Any:
        if steps is None:
            return build(kind, data)
        before, after, wrapped = steps

        def validated(item: Any) -> Any:
            item = before(kind, item, mode)
            if isinstance(item, kind):
                return item
            return after(kind, build(kind, item), mode, rebuild)

        return wrapped(kind, data, mode, validated)

    def model_construct(kind, _fields_set=None, **values):
        mine, rest = _split(shadow, values)
        made = native.__dict__["model_construct"].__get__(None, kind)(
            _fields_set=set(_fields_set) if _fields_set is not None else set(values), **rest)
        extra = shadow.model_construct(**mine)
        held = made._protocore_dict()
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
        return make(kind, data, "json")

    def extra_of(self):
        held = self._protocore_dict()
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
        # The subclass's fields go after the parent's and before the
        # parent's computed ones, where Pydantic puts every computed field.
        computed = [key for key in dumped if key not in native.model_fields]
        tail = {key: dumped.pop(key) for key in computed}
        dumped.update(extra_of(self).model_dump(include=part(True, include), exclude=part(True, exclude), **kwargs))
        dumped.update(tail)
        if decorated_dump is None:
            return dumped
        return decorated_dump(self, dumped, {"include": include, "exclude": exclude, **kwargs})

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
