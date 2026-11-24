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

A ``model_post_init`` the subclass (or a Python base of it) defines is called
as Pydantic calls it: on the instance each constructor, ``model_validate``,
``model_validate_json``, ``model_validate_strings`` and ``model_construct``
builds, after the fields (and their validators) and before the model's
``after`` validators, with the ``context`` the call was given (``None`` from
the constructor and ``model_construct``); not on an instance
``model_validate`` hands back as it is, nor on a copy. Whether it is called
is decided once, when the class is made: a subclass that defines none pays
nothing.

A subclass with an ``__init__`` of its own (or a Python base that has one) is
built by the constructor first, from the keywords of the call, and its
``__init__`` runs on the instance after that: ``super().__init__(**data)`` is
the native model's ``__init__`` (a base the class gets in its MRO), which, when
``data`` is what the constructor read, calls ``model_post_init`` - inside it,
as Pydantic does - and refuses anything else (the instance cannot be
initialised twice from other values). ``model_validate`` and
``model_validate_json`` call the ``__init__`` with the input, as Pydantic's
custom-init schema does.
"""
from __future__ import annotations

import collections.abc
import inspect
import json as _json
import sys
import typing
import weakref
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


def _merge_config(cls: type) -> None:
    """``cls.model_config``: its parent's, updated by what its own body states,
    as Pydantic merges a model's configuration (every class gets its own mapping)."""
    own = cls.__dict__.get("model_config")
    parent = next((base.__dict__["model_config"] for base in cls.__mro__[1:]
                   if "model_config" in base.__dict__), {})
    cls.model_config = {**parent, **(own or {})}


def _core_config(kind: type) -> Any:
    """The ``config`` a validator's ``info`` carries: Pydantic's core configuration
    of the class, made from its ``model_config`` and titled with its name."""
    from pydantic._internal._config import ConfigWrapper

    return ConfigWrapper(kind.model_config, check=False).core_config(title=kind.__name__)


def _retitled(error: Any, kind: type, input_type: str = "python") -> Any:
    """``error`` about the class ``kind`` the caller called, as Pydantic names it."""
    import pydantic_core

    if error.title == kind.__name__:
        return error
    lines = [{key: line[key] for key in ("type", "loc", "input", "ctx") if key in line}
             for line in error.errors(include_url=False)]
    try:
        return pydantic_core.ValidationError.from_exception_data(kind.__name__, lines, input_type=input_type)
    except (TypeError, KeyError, ValueError):
        return error


def _defines_post_init(cls: type, native: type) -> bool:
    """Whether a class of ``cls``'s MRO before ``native`` defines ``model_post_init``,
    as Pydantic asks when it makes the class (``get_model_post_init``)."""
    for klass in cls.__mro__:
        if klass is native:
            return False
        if "model_post_init" in klass.__dict__:
            return True
    return False


#: Instances a constructor has built whose own ``__init__`` has not yet called
#: ``super().__init__``: id -> (weak reference, the data the constructor read,
#: the validation context). The entry goes when the instance does.
_PENDING: dict[int, tuple[Any, dict, Any]] = {}
#: The base that gives a class with an ``__init__`` of its own a
#: ``super().__init__``, by native class.
_SHIMS: dict[type, type] = {}


def _unbuilt(message: str) -> Exception:
    from protocore._rs import UnbuiltError

    return UnbuiltError(message)


def _has_custom_init(cls: type) -> bool:
    init = cls.__init__
    return init is not object.__init__ and not getattr(init, "__protocore_shim__", False)


def _expect_init(made: Any, data: dict, context: Any) -> None:
    key = id(made)
    _PENDING[key] = (weakref.ref(made, lambda _gone, key=key: _PENDING.pop(key, None)), data, context)


def _shim_init(self: Any, native: type, args: tuple, data: dict) -> None:
    """``super().__init__(**data)`` of a class with an ``__init__`` of its own."""
    if args:
        raise TypeError(f"BaseModel.__init__() takes 1 positional argument but {len(args) + 1} were given")
    entry = _PENDING.get(id(self))
    name = type(self).__name__
    if entry is None or entry[0]() is not self:
        raise _unbuilt(
            f"{name}.__init__ called super().__init__() on an instance the constructor did not build: the "
            f"native {native.__name__} is built by its constructor, before the class's __init__ runs "
            "(area types)")
    _, given, context = entry
    try:
        same = given == data
    except Exception:  # noqa: BLE001 - values that do not compare are not the same
        same = False
    if not same:
        raise _unbuilt(
            f"{name}.__init__ passed super().__init__() other keywords than the call gave: the native "
            f"{native.__name__} is built from the keywords of the call, before the class's __init__ runs, "
            "and cannot be initialised again with other values (area types)")
    if _defines_post_init(type(self), native):
        self.model_post_init(context)


def _init_shim(native: type) -> type:
    shim = _SHIMS.get(native)
    if shim is None:
        def __init__(self, *args, **data):
            _shim_init(self, native, args, data)

        __init__.__protocore_shim__ = True  # type: ignore[attr-defined]
        shim = type(native.__name__, (native,), {
            "__init__": __init__, "__slots__": (), "__module__": native.__module__,
            "__qualname__": native.__qualname__, "__doc__": native.__doc__,
            "__protocore_init_shim__": True,
        })
        _SHIMS[native] = shim
    return shim


def _unbound(cls: type, name: str) -> Any:
    """The classmethod ``name`` ``cls`` has, as a function of the class it is called on, without
    the ``__init__`` call a base with an ``__init__`` of its own makes (its ``built``)."""
    raw = inspect.getattr_static(cls, name)
    if isinstance(raw, classmethod):
        return getattr(raw.__func__, "__protocore_built__", raw.__func__)
    return lambda kind, *args, **kwargs: raw.__get__(None, kind)(*args, **kwargs)


def _custom_init(cls: type, native: type, post_init: bool) -> None:
    """A class with an ``__init__`` of its own: the constructors build the instance, the ``__init__``
    runs on it, and ``super().__init__`` is where ``model_post_init`` is called."""
    shim = _init_shim(native)
    if native in cls.__bases__:
        cls.__bases__ = tuple(shim if base is native else base for base in cls.__bases__)
    built = cls.__dict__["__new__"]

    def __new__(kind, /, *args, **data):
        if args:
            raise _unbuilt(
                f"{kind.__name__}(...) with positional arguments is not built: the class defines its own "
                f"__init__, and the native {native.__name__} reads the keywords of the call before it runs "
                "(area types)")
        made = built(kind, **data)
        _expect_init(made, dict(data), None)
        return made

    validate = _unbound(cls, "model_validate")
    validate_json = _unbound(cls, "model_validate_json")
    construct = _unbound(cls, "model_construct")

    def initialised(kind, made, data):
        if not isinstance(data, collections.abc.Mapping):
            return made
        data = dict(data)
        # Pydantic calls the class's __init__ with the input; the context
        # does not reach it, so it does not reach model_post_init either.
        _expect_init(made, data, None)
        type(made).__init__(made, **data)
        return made

    def model_validate(kind, obj, *, context=None, **options):
        made = validate(kind, obj, context=context, **options)
        return made if isinstance(obj, kind) else initialised(kind, made, obj)

    def model_validate_json(kind, json_data, *, context=None, **options):
        made = validate_json(kind, json_data, context=context, **options)
        return initialised(kind, made, _json.loads(json_data))

    def model_construct(kind, _fields_set=None, **values):
        made = construct(kind, _fields_set, **values)
        if post_init:
            made.model_post_init(None)
        return made

    model_validate.__protocore_built__ = validate  # type: ignore[attr-defined]
    model_validate_json.__protocore_built__ = validate_json  # type: ignore[attr-defined]
    model_construct.__protocore_built__ = construct  # type: ignore[attr-defined]
    cls.__new__ = __new__
    cls.model_validate = classmethod(model_validate)
    cls.model_validate_json = classmethod(model_validate_json)
    cls.model_construct = classmethod(model_construct)


def install_group(cls: type, native: type) -> None:
    """A Python subclass of the native ``ConstantGroup``: a copy of each field of its own, and a
    ``model_post_init`` it defines is called after each constructor, with the call's ``context``."""
    # A copy of each field as the bases state it, as Pydantic gives a subclass.
    cls.model_fields = _inherited_fields(cls, native)
    if _defines_post_init(cls, native):
        _naming_constructor(cls, native, True)


def _naming_constructor(cls: type, native: type, post_init: bool = False) -> None:
    """The constructor of a subclass that adds no fields: the native one, its refusal
    naming the subclass, as the reference's does; with ``post_init``, the
    native constructors followed by the class's ``model_post_init``."""
    import pydantic_core

    make = native.__new__

    def __new__(kind, /, *args, **data):
        try:
            made = make(kind, *args, **data)
        except pydantic_core.ValidationError as error:
            raise _retitled(error, kind) from None
        if post_init:
            made.model_post_init(None)
        return made

    cls.__new__ = __new__
    if not post_init:
        return
    validate = native.__dict__["model_validate"]
    validate_json = native.__dict__["model_validate_json"]
    construct = native.__dict__["model_construct"]

    def model_validate(kind, obj, *, context=None, **options):
        _validation_options(kind, native, "model_validate", _VALIDATE_OPTIONS, options)
        if isinstance(obj, kind):
            # Handed back as it is, as Pydantic's (revalidation "never") does.
            return obj
        made = validate.__get__(None, kind)(obj)
        made.model_post_init(context)
        return made

    def model_validate_json(kind, json_data, *, context=None, **options):
        _validation_options(kind, native, "model_validate_json", _VALIDATE_JSON_OPTIONS, options)
        made = validate_json.__get__(None, kind)(json_data)
        made.model_post_init(context)
        return made

    def model_construct(kind, _fields_set=None, **values):
        made = construct.__get__(None, kind)(_fields_set, **values)
        made.model_post_init(None)
        return made

    cls.model_validate = classmethod(model_validate)
    cls.model_validate_json = classmethod(model_validate_json)
    cls.model_construct = classmethod(model_construct)


def install(cls: type, native: type) -> None:
    import pydantic
    from pydantic.fields import FieldInfo

    _merge_config(cls)
    inherited = _inherited_fields(cls, native)
    stated = _own_annotations(cls)
    own = {name: hint for name, hint in stated.items()
           if name not in native.model_fields and not name.startswith("_")
           and typing.get_origin(hint) is not typing.ClassVar and not str(hint).startswith("ClassVar")}
    parents = [base.__dict__["__protocore_fields__"] for base in cls.__mro__[1:]
               if "__protocore_fields__" in base.__dict__]
    decorators = _decorators_of(cls, native, own)
    post_init = _defines_post_init(cls, native)
    # A class with an __init__ of its own calls model_post_init from inside it.
    custom = "__protocore_init_shim__" not in cls.__dict__ and _has_custom_init(cls)
    if not own and not parents and decorators is None:
        cls.model_fields = inherited
        _naming_constructor(cls, native, post_init and not custom)
        if custom:
            _custom_init(cls, native, post_init)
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
    _wire(cls, native, shadow, decorators, post_init and not custom, inherited)
    if custom:
        _custom_init(cls, native, post_init)


def _inherited_fields(cls: type, native: type) -> dict[str, Any]:
    """The native fields of ``cls``: a copy of each ``FieldInfo`` its bases state
    now, as Pydantic gives a subclass a copy of its parent's (the last base
    first, so the first base wins), so a default a rebuild changed on the
    parent before the class was made is the class's, and one changed on it
    afterwards is not. The extension makes the defaults these copies state
    the class's when it is made (``model_api::inherit``)."""
    import copy

    stated: dict[str, Any] = {}
    for base in reversed(cls.__bases__):
        if isinstance(base, type) and issubclass(base, native):
            stated.update(base.model_fields)
    return {name: copy.copy(stated.get(name, info)) for name, info in native.model_fields.items()}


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


_MISSING = object()

#: The key ``before`` hands ``after`` what the fields' validators made under.
_EXACT = object()


def _json_text(value: Any) -> str:
    import json

    return json.dumps(value, allow_nan=False)


class ValidationInfo:
    """What a validator taking ``info`` is handed, as Pydantic's ``ValidationInfo`` reads.

    ``data`` is the fields validated before the one validated, as Pydantic
    hands them: each earlier field given and validated (by its own
    validators and its type), each earlier one not given at its default, a
    field that failed left out; ``None`` for a model validator. What only the
    types make of the earlier fields is worked out when ``data`` is read.
    """

    __slots__ = ("_data", "field_name", "mode", "context", "config")

    def __init__(self, data: Any, field_name: str | None, mode: str, context: Any, config: Any) -> None:
        self._data = data
        self.field_name = field_name
        self.mode = mode
        self.context = context
        self.config = config

    @property
    def data(self) -> Any:
        if isinstance(self._data, _Later):
            self._data = self._data.make()
        return self._data

    def __repr__(self) -> str:
        return (f"ValidationInfo(config={self.config!r}, context={self.context!r}, data={self.data!r}, "
                f"field_name={self.field_name!r})")


class _Later:
    """``ValidationInfo.data`` made when it is first read."""

    __slots__ = ("make",)

    def __init__(self, make: Any) -> None:
        self.make = make



class SerializationInfo:
    """What a model serializer taking ``info`` is handed, as Pydantic's ``SerializationInfo`` reads.

    A model serializer's has no ``field_name``: reading it raises
    ``AttributeError``, as Pydantic's does.
    """

    __slots__ = ("include", "exclude", "context", "mode", "by_alias", "exclude_unset", "exclude_defaults",
                 "exclude_none", "exclude_computed_fields", "round_trip", "serialize_as_any",
                 "polymorphic_serialization")

    def __init__(self, options: dict) -> None:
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
        self.polymorphic_serialization = options.get("polymorphic_serialization")

    def mode_is_json(self) -> bool:
        return self.mode == "json"

    def __repr__(self) -> str:
        return (f"SerializationInfo(include={self.include!r}, exclude={self.exclude!r}, "
                f"context={self.context!r}, mode={self.mode!r}, by_alias={bool(self.by_alias)!r}, "
                f"exclude_unset={self.exclude_unset!r}, exclude_defaults={self.exclude_defaults!r}, "
                f"exclude_none={self.exclude_none!r}, exclude_computed_fields={self.exclude_computed_fields!r}, "
                f"round_trip={self.round_trip!r}, serialize_as_any={self.serialize_as_any!r})")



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

    def call_validator(decorator: Any, kind: str, args: tuple, info: ValidationInfo) -> Any:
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

    names = [*native.model_fields, *shadow.model_fields]

    def validators_of(field: str) -> list[Any]:
        """The field's validators, the innermost first, as Pydantic wraps
        the field's type: the version 1 ones, then the ``@field_validator``s,
        each in the order the class declares it."""
        return [decorator for decorator in [*infos.validators.values(), *infos.field_validators.values()]
                if field in fields_of(decorator, [field])]

    field_types: dict[tuple[type, str], Any] = {}

    def field_type(kind: type, field: str) -> Any:
        """``validate(value, mode, context)`` of the field's type alone, as
        the class reads it."""
        key = (kind, field)
        if key not in field_types:
            if field in shadow.model_fields:
                def validate(value: Any, mode: str, context: Any) -> Any:
                    _complete(shadow)
                    made = shadow.__pydantic_validator__.validate_assignment(
                        shadow.model_construct(), field, value, context=context)
                    return getattr(made, field)
            else:
                from pydantic import ConfigDict

                annotation = native.model_fields[field].rebuild_annotation()
                known = set(ConfigDict.__annotations__)
                config = {k: v for k, v in kind.model_config.items()
                          if k in known and k not in ("title", "frozen", "extra")}
                try:
                    adapter = TypeAdapter(annotation, config=ConfigDict(**config) if config else None)
                except Exception:  # noqa: BLE001 - a type that takes no configuration of its own
                    adapter = TypeAdapter(annotation)

                def validate(value: Any, mode: str, context: Any) -> Any:
                    if mode == "json":
                        try:
                            text = _json_text(value)
                        except (TypeError, ValueError):
                            text = None
                        if text is not None:
                            return adapter.validate_json(text, context=context)
                    return adapter.validate_python(value, context=context)
            field_types[key] = validate
        return field_types[key]

    def default_of(kind: type, name: str, found: dict) -> Any:
        # The class's own copy of the field: a default it inherited changed
        # is the one it fills in.
        info = kind.model_fields.get(name) or shadow.model_fields[name]
        if info.is_required():
            return _MISSING
        return info.get_default(call_default_factory=True, validated_data=found)

    def before(kind: type, data: Any, mode: str, context: Any) -> Any:
        """The model's ``before`` validators, then each field's validators in
        the order of the fields, as Pydantic runs them: a field's own
        validators around its type, ``info.data`` the fields before it as
        validated. What a field's validators made is what the native class
        and the fields model then read; ``_EXACT`` carries the values the
        ``after``, ``wrap`` and ``plain`` validators returned, held as they
        are, and the fields they ran for."""
        config = _core_config(kind)
        for decorator in reversed(model_validators):
            if decorator.info.mode == "before":
                data = call_validator(decorator, "model", (data,), ValidationInfo(None, None, mode, context, config))
        if not isinstance(data, dict):
            return data
        data = dict(data)
        errors = []
        validated: dict[str, Any] = {}
        # Earlier fields given without validators of their own: their type
        # alone makes their value, worked out when a validator reads it.
        pending: list[str] = []
        exact: dict[str, Any] = {}
        ran: set[str] = set()

        # Fields given and refused: not in ``info.data``, as in Pydantic's, which
        # holds the fields that validated (a refused field is not given its
        # default instead).
        failed: set[str] = set()

        def data_now(names_before: list[str], known: dict, waiting: list[str], refused: frozenset) -> Any:
            def make() -> dict:
                found = {}
                for name in names_before:
                    if name in refused:
                        continue
                    if name in known:
                        found[name] = known[name]
                    elif name in waiting:
                        try:
                            found[name] = field_type(kind, name)(data[name], mode, context)
                        except pydantic_core.ValidationError:
                            continue
                    else:
                        default = default_of(kind, name, found)
                        if default is not _MISSING:
                            found[name] = default
                return found
            return _Later(make)

        for position, field in enumerate(names):
            if field not in data:
                continue
            chain = [d for d in validators_of(field) if d.info.mode in ("before", "after", "plain", "wrap")]
            if not chain:
                pending.append(field)
                continue
            ran.add(field)
            given = data[field]
            info = ValidationInfo(data_now(names[:position], dict(validated), list(pending), frozenset(failed)),
                                  field, mode, context, config)
            typed: dict[str, Any] = {}

            def step(index: int, value: Any, chain=chain, info=info, field=field, typed=typed) -> Any:
                if index < 0:
                    typed["input"] = value
                    out = field_type(kind, field)(value, mode, context)
                    typed["value"] = out
                    return out
                decorator = chain[index]
                how = decorator.info.mode
                if how == "before":
                    return step(index - 1, call_validator(decorator, "field", (value,), info))
                if how == "after":
                    return call_validator(decorator, "field", (step(index - 1, value),), info)
                if how == "wrap":
                    return call_validator(decorator, "field",
                                          (value, lambda item: step(index - 1, item)), info)
                return call_validator(decorator, "field", (value,), info)

            try:
                result = step(len(chain) - 1, given)
            except (ValueError, AssertionError) as error:
                failed.add(field)
                if isinstance(error, pydantic_core.ValidationError):
                    # The type refused it: the native class says how.
                    data[field] = typed.get("input", given)
                    continue
                errors.append(_line_error(error, (field,), given))
                continue
            validated[field] = result
            if all(d.info.mode == "before" for d in chain):
                data[field] = result
            else:
                data[field] = typed["value"] if "value" in typed else result
                exact[field] = result
        if errors:
            raise pydantic_core.ValidationError.from_exception_data(kind.__name__, errors, input_type="python")
        data[_EXACT] = (exact, ran)
        return data

    def after(kind: type, made: Any, mode: str, rebuild: Any, context: Any,
              exact: dict | None = None, ran: set | None = None, post_init: bool = False) -> Any:
        """The fields' ``after`` validators not run with the field's others
        (``before``), then ``model_post_init`` (with ``post_init``), then the
        model's, as Pydantic orders them."""
        config = _core_config(kind)
        values = {name: getattr(made, name) for name in names}
        changed: dict[str, Any] = {}
        for name, value in (exact or {}).items():
            if values.get(name) is not value:
                values[name] = changed[name] = value
        errors = []
        # A default is not validated (Pydantic's validate_default=False).
        given = set(made.model_fields_set) - (ran or set())
        for decorator in field_validators:
            if decorator.info.mode != "after":
                continue
            for field in fields_of(decorator, [name for name in values if name in given]):
                value = values[field]
                earlier = {name: values[name] for name in names[:names.index(field)]}
                try:
                    new = call_validator(decorator, "field", (value,),
                                         ValidationInfo(earlier, field, mode, context, config))
                except (ValueError, AssertionError) as error:
                    errors.append(_line_error(error, (field,), value))
                    continue
                if new is not value:
                    values[field] = changed[field] = new
        if errors:
            raise pydantic_core.ValidationError.from_exception_data(kind.__name__, errors, input_type="python")
        if changed:
            made = rebuild(made, changed)
        if post_init:
            made.model_post_init(context)
        return model_after(kind, made, mode, context)

    def model_after(kind: type, made: Any, mode: str, context: Any) -> Any:
        """The model's ``after`` validators."""
        config = _core_config(kind)
        for decorator in model_validators:
            if decorator.info.mode != "after":
                continue
            try:
                result = call_validator(decorator, "model", (made,), ValidationInfo(None, None, mode, context, config))
            except (ValueError, AssertionError) as error:
                raise pydantic_core.ValidationError.from_exception_data(
                    kind.__name__, [_line_error(error, (), made)], input_type="python") from None
            if isinstance(result, kind):
                made = result
        return made

    def wrapped(kind: type, data: Any, mode: str, build: Any, context: Any) -> Any:
        """``build`` inside the model's ``wrap`` validators, the first declared outermost."""
        config = _core_config(kind)
        step = build
        for decorator in reversed(model_validators):
            if decorator.info.mode != "wrap":
                continue

            def step(item: Any, inner: Any = step, decorator: Any = decorator) -> Any:
                try:
                    return call_validator(decorator, "model", (item, inner),
                                          ValidationInfo(None, None, mode, context, config))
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

    field_adapters: dict[str, Any] = {}

    def field_dump(name: str, value: Any, mode: str) -> Any:
        if name not in field_adapters:
            field_adapters[name] = TypeAdapter(native.model_fields[name].rebuild_annotation())
        return field_adapters[name].dump_python(value, mode=mode)

    def unshaped(self: Any, fields: dict, options: dict) -> dict:
        """``fields`` as the parent's fields dump without the parent's own
        ``@model_serializer``, which a subclass's replaces: a native field the
        options keep but the parent's serializer left out is put back, in its
        place, as Pydantic's handler writes it."""
        include, exclude = options.get("include"), options.get("exclude")
        given = self.model_fields_set
        out: dict[str, Any] = {}
        stated = type(self).model_fields
        for name, info in native.model_fields.items():
            info = stated.get(name, info)
            if name in fields:
                out[name] = fields[name]
                continue
            keep, _, _ = selected(name, include, exclude)
            if not keep or (options.get("exclude_unset") and name not in given):
                continue
            value = getattr(self, name)
            if value is None and options.get("exclude_none"):
                continue
            if options.get("exclude_defaults") and not info.is_required():
                default = info.get_default(call_default_factory=True, validated_data={})
                if value == default:
                    continue
            out[name] = field_dump(name, value, options.get("mode", "python"))
        for key, item in fields.items():
            out.setdefault(key, item)
        return out

    def dump(self: Any, make_fields: Any, options: dict) -> Any:
        """The dump of the declared fields (``make_fields()``), with the
        computed fields after them, and the model serializer around it: it is
        called first, and the fields are dumped when its handler is."""
        mode = options.get("mode", "python")
        include, exclude = options.get("include"), options.get("exclude")

        def fields_now() -> dict:
            fields = make_fields()
            if model_serializer is not None:
                fields = unshaped(self, fields, options)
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
            return fields

        if model_serializer is None:
            return fields_now()
        any_serializer = _any_serializer()
        func = model_serializer.func
        takes_info = _decorators.inspect_model_serializer(func, model_serializer.info.mode)
        args = (self,)
        if model_serializer.info.mode == "wrap":
            args += (lambda item: fields_now() if item is self else any_serializer.to_python(item, mode=mode),)
        if takes_info:
            args += (SerializationInfo(options),)
        return any_serializer.to_python(func(*args), mode=mode)

    return (before, after, wrapped, model_after), dump


#: The keyword options of Pydantic's ``model_validate`` and ``model_validate_json``
#: besides ``context``.
_VALIDATE_OPTIONS = ("strict", "extra", "from_attributes", "by_alias", "by_name")
_VALIDATE_JSON_OPTIONS = ("strict", "extra", "by_alias", "by_name")

#: The keyword options of Pydantic's ``model_dump_json`` besides ``indent`` and
#: ``ensure_ascii`` (``mode`` is not one: the dump is JSON).
_DUMP_JSON_OPTIONS = frozenset({
    "include", "exclude", "context", "by_alias", "exclude_unset", "exclude_defaults", "exclude_none",
    "exclude_computed_fields", "round_trip", "warnings", "fallback", "serialize_as_any",
    "polymorphic_serialization",
})


def _validation_options(kind: type, native: type, method: str, known: tuple[str, ...], options: dict) -> None:
    """Refuse, as a ``TypeError``, every option the validation would not honour.

    The native fields are validated by the native class, which takes none of
    these options (``Message.model_validate(..., strict=True)`` is a
    ``TypeError``), so the subclass refuses them the same way rather than
    validating as if they were not given. A value that asks for nothing
    (``None``, the default of each; ``False`` for ``strict`` and
    ``from_attributes``, which no native model's configuration turns on) is
    what Pydantic does without it, and is taken. A name Pydantic does not know
    is refused as Pydantic refuses it.
    """
    for name, value in options.items():
        if name not in known:
            raise TypeError(f"BaseModel.{method}() got an unexpected keyword argument '{name}'")
        if value is None or (value is False and name in ("strict", "from_attributes")):
            continue
        raise TypeError(
            f"{kind.__name__}.{method}() got an unexpected keyword argument '{name}': the fields of "
            f"{native.__name__}, a native model, are validated without {name}={value!r}"
        )


def _wire(cls: type, native: type, shadow: type, infos: Any = None, post_init: bool = False,
          inherited: dict | None = None) -> None:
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

    def make(kind: type, data: Any, mode: str = "python", context: Any = None) -> Any:
        try:
            if steps is None:
                made = build(kind, data)
                if post_init:
                    made.model_post_init(context)
                return made
            before, after, wrapped, model_after = steps

            def validated(item: Any) -> Any:
                if isinstance(item, kind):
                    # An instance passes through, as Pydantic's revalidation
                    # "never" passes it: the model's wrap and after
                    # validators see it, its fields' validators and
                    # model_post_init do not.
                    return model_after(kind, item, mode, context)
                item = before(kind, item, mode, context)
                if isinstance(item, kind):
                    return item
                exact, ran = item.pop(_EXACT, ({}, set())) if isinstance(item, dict) else ({}, set())
                return after(kind, build(kind, item), mode, rebuild, context, exact, ran, post_init)

            return wrapped(kind, data, mode, validated, context)
        except pydantic_core.ValidationError as error:
            # The native fields' refusal names the native class; the
            # reference's names the class called.
            raise _retitled(error, kind, mode) from None

    def model_construct(kind, _fields_set=None, **values):
        mine, rest = _split(shadow, values)
        made = native.__dict__["model_construct"].__get__(None, kind)(
            _fields_set=set(_fields_set) if _fields_set is not None else set(values), **rest)
        extra = shadow.model_construct(**mine)
        held = made._protocore_dict()
        for name in shadow.model_fields:
            if name in mine or hasattr(extra, name):
                held[name] = mine[name] if name in mine else getattr(extra, name)
        if post_init:
            made.model_post_init(None)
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

    def model_validate(kind, obj, *, context=None, **options):
        _validation_options(kind, native, "model_validate", _VALIDATE_OPTIONS, options)
        if isinstance(obj, kind):
            return obj if steps is None else make(kind, obj, "python", context)
        if not isinstance(obj, collections.abc.Mapping):
            refuse(kind, obj, "python")
        return make(kind, obj, "python", context)

    def model_validate_json(kind, json_data, *, context=None, **options):
        _validation_options(kind, native, "model_validate_json", _VALIDATE_JSON_OPTIONS, options)
        data = _json.loads(json_data)
        if not isinstance(data, collections.abc.Mapping):
            refuse(kind, data, "json")
        return make(kind, data, "json", context)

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

        def fields() -> dict:
            dumped = native.model_dump(self, include=part(False, include), exclude=part(False, exclude), **kwargs)
            # The subclass's fields go after the parent's and before the
            # parent's computed ones, where Pydantic puts every computed field.
            computed = [key for key in dumped if key not in native.model_fields]
            tail = {key: dumped.pop(key) for key in computed}
            dumped.update(extra_of(self).model_dump(include=part(True, include), exclude=part(True, exclude),
                                                    **kwargs))
            dumped.update(tail)
            return dumped

        if decorated_dump is None:
            return fields()
        return decorated_dump(self, fields, {"include": include, "exclude": exclude, **kwargs})

    def model_dump_json(self, *, indent=None, ensure_ascii=False, **kwargs):
        for name in kwargs:
            if name not in _DUMP_JSON_OPTIONS:
                raise TypeError(f"BaseModel.model_dump_json() got an unexpected keyword argument '{name}'")
        dumped = model_dump(self, mode="json", **kwargs)
        return pydantic_core.to_json(dumped, indent=indent, ensure_ascii=ensure_ascii).decode()

    def model_json_schema(kind, *args, **kwargs):
        # Of the class called, so a default a rebuild changed is stated.
        schema = dict(native.__dict__["model_json_schema"].__get__(None, kind)(*args, **kwargs))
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
    cls.model_fields = {**(inherited if inherited is not None else native.model_fields), **shadow.model_fields}
