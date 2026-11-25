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
import contextvars
import copy
import functools
import inspect
import sys
import threading
import typing
import warnings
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


#: The attribute of a subclass's fields model that holds the names it was made
#: with, while a name its annotations state is not defined yet. (A module-level
#: table keyed by the model would keep the model, and the classes of the
#: namespace, for the life of the process.)
_DEFERRED = "__protocore_deferred__"


def _complete(shadow: type) -> None:
    """Make a fields model not fully defined again with the caller's names, as Pydantic
    rebuilds a model on its first use with the namespace of the frame that uses it."""
    namespace = shadow.__dict__.get(_DEFERRED)
    if namespace is None or shadow.__pydantic_complete__:
        return
    shadow.model_rebuild(_types_namespace={**namespace, **_defining_locals()}, raise_errors=False)
    if shadow.__pydantic_complete__:
        delattr(shadow, _DEFERRED)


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


#: Instances an ``__init__`` of ours has built, by id, while ``type.__call__`` is
#: yet to call the ``__init__`` it calls after every constructor: (weak
#: reference, whether that call is to be skipped). The entry goes when the call
#: is made, or with the instance.
_BUILT: dict[int, list] = {}
#: The attributes of a class with an ``__init__`` of its own that this module sets (on the
#: class, so that no table of the module holds the class): the constructor it builds an
#: instance with (the native one, naming the class) with whether the class has a
#: ``model_post_init``, the model's ``after`` validators, and its stand-in class.
_CUSTOM = "__protocore_custom__"
_AFTER = "__protocore_after__"
_STANDIN = "__protocore_standin__"
#: Whether the constructors leave ``model_post_init`` out (an instance built to be compared).
_QUIET: contextvars.ContextVar = contextvars.ContextVar("protocore_quiet", default=False)


def _unbuilt(message: str) -> Exception:
    from protocore._rs import UnbuiltError

    return UnbuiltError(message)


def _has_custom_init(cls: type) -> bool:
    init = cls.__init__
    return init is not object.__init__ and not getattr(init, "__protocore_shim__", False)


def _track(made: Any) -> None:
    key = id(made)
    _BUILT[key] = [weakref.ref(made, lambda _gone, key=key: _BUILT.pop(key, None)), True]


_OWN = frozenset({"_kind", "_real", "_before", "_origin", "__class__", "__dict__"})
#: Pydantic's properties and the slot each reads, which an instance not initialised yet lacks.
_UNINITIALISED = {"model_fields_set": "__pydantic_fields_set__", "model_extra": "__pydantic_extra__"}


def _absent(kind: type, name: str, slot: bool = False) -> AttributeError:
    """The ``AttributeError`` an instance of ``kind`` gives for ``name`` it does not have.

    The text names the type as the interpreter in use names it (the class's
    ``__name__`` up to 3.12, ``module.qualname`` from 3.13 on, and the
    wording of a slot that was never set), so it is made by the interpreter
    from a class of the same name, qualname and module that has no such
    attribute (or has the slot, unset) and not spelled out here.
    """
    ghost = type(kind.__name__, (), {
        "__module__": kind.__module__, "__qualname__": kind.__qualname__, "__slots__": (name,) if slot else (),
    })
    try:
        getattr(ghost(), name)
    except AttributeError as error:
        return error
    return AttributeError(name)  # pragma: no cover - the ghost has no such attribute


class _StandinMeta(type):
    """The class of a stand-in: ``type(self)`` in the body of an ``__init__`` before
    ``super().__init__()``. It answers as the class it stands for (the attributes,
    a call, ``isinstance``, ``issubclass`` and ``==``); it is not that class, so
    ``type(self) is Cls`` is false until the call (after it ``self`` is the built instance)."""

    def __getattr__(cls, name: str) -> Any:
        if name == "__protocore_kind__":
            raise AttributeError(name)
        return getattr(cls.__protocore_kind__, name)

    def __call__(cls, *args: Any, **kwargs: Any) -> Any:
        return cls.__protocore_kind__(*args, **kwargs)

    def __instancecheck__(cls, obj: Any) -> bool:
        kind = cls.__dict__.get("__protocore_kind__")
        return type.__instancecheck__(cls, obj) if kind is None else isinstance(obj, kind)

    def __subclasscheck__(cls, sub: Any) -> bool:
        kind = cls.__dict__.get("__protocore_kind__")
        return type.__subclasscheck__(cls, sub) if kind is None else issubclass(sub, kind)

    def __eq__(cls, other: Any) -> bool:
        kind = cls.__dict__.get("__protocore_kind__")
        return cls is other or (kind is not None and other is kind)

    def __hash__(cls) -> int:
        kind = cls.__dict__.get("__protocore_kind__")
        return type.__hash__(cls) if kind is None else hash(kind)


class _Standin(metaclass=_StandinMeta):
    """The ``self`` of a class's ``__init__`` while its body runs, until ``super().__init__(**data)``.

    A native model is built whole by its constructor, from the keywords the
    ``__init__`` passes ``super().__init__()``, so the instance does not
    exist while the body runs up to that call. The stand-in is what the
    body holds: it passes ``isinstance`` and ``super()`` as the class
    (``__class__``), answers the class's own attributes, refuses a field
    as an instance not initialised yet does (``AttributeError``), keeps
    what the body assigns, and is the built instance from the call of
    ``super().__init__()`` on: every read, assignment and deletion goes to it.
    That call also hands the built instance to the body itself (``_rebind``): the
    locals of the frames the call came from that held the stand-in hold the
    instance, so what the body does with ``self`` after the call (``type(self)``,
    ``weakref.ref(self)``, ``object.__setattr__``, ``copy``, ``pickle``) is done on it.
    What still holds the stand-in is a reference taken before the call.
    """

    # ``_origin`` is set by ``_initialise`` for the length of the body (the frame that runs it), and is ``None``
    # after it; a stand-in made any other way has none.
    __slots__ = ("_kind", "_real", "_before", "_origin", "__dict__")

    def __init__(self, kind: type) -> None:
        put = object.__setattr__
        put(self, "_kind", kind)
        put(self, "_real", None)
        put(self, "_before", {})

    @property  # type: ignore[misc]
    def __class__(self) -> type:  # noqa: A003 - what isinstance and super() read
        real = object.__getattribute__(self, "_real")
        return type(real) if real is not None else object.__getattribute__(self, "_kind")

    def __getattribute__(self, name: str) -> Any:
        if name in _OWN:
            if name == "__dict__":
                real = object.__getattribute__(self, "_real")
                if real is not None:
                    # The instance's dictionary, as a reference kept from before the call asks it.
                    return real.__dict__
            return object.__getattribute__(self, name)
        real = object.__getattribute__(self, "_real")
        if real is not None:
            try:
                return getattr(real, name)
            except AttributeError:
                # Put on the stand-in with ``object.__setattr__`` after the call, and not yet handed over
                # (``_initialise`` hands it to the instance when the body returns).
                put = object.__getattribute__(self, "__dict__")
                if name in put:
                    return put[name]
                raise
        kind = object.__getattribute__(self, "_kind")
        before = object.__getattribute__(self, "_before")
        if name in before:
            return before[name]
        # What the body put in the instance's dictionary itself (``object.__setattr__``).
        put = object.__getattribute__(self, "__dict__")
        if name in put:
            return put[name]
        if name in _UNINITIALISED:
            # What Pydantic's property reads off an empty instance.
            raise _absent(kind, _UNINITIALISED[name], slot=True) from None
        try:
            found = inspect.getattr_static(kind, name)
        except AttributeError:
            raise _absent(kind, name) from None
        get = getattr(type(found), "__get__", None)
        if get is None:
            return found
        try:
            return get(found, self, kind)
        except (TypeError, AttributeError):
            raise _absent(kind, name) from None

    def __setattr__(self, name: str, value: Any) -> None:
        real = object.__getattribute__(self, "_real")
        if real is not None:
            setattr(real, name, value)
        else:
            object.__getattribute__(self, "_before")[name] = value

    def __delattr__(self, name: str) -> None:
        real = object.__getattribute__(self, "_real")
        if real is not None:
            delattr(real, name)
        elif object.__getattribute__(self, "_before").pop(name, _MISSING) is _MISSING:
            raise AttributeError(name)

    def __repr__(self) -> str:
        real = object.__getattribute__(self, "_real")
        return repr(real) if real is not None else f"{object.__getattribute__(self, '_kind').__name__}()"

    def __str__(self) -> str:
        real = object.__getattribute__(self, "_real")
        return str(real) if real is not None else repr(self)

    def __eq__(self, other: Any) -> Any:
        real = object.__getattribute__(self, "_real")
        return real == other if real is not None else self is other

    def __hash__(self) -> int:
        real = object.__getattribute__(self, "_real")
        return hash(real) if real is not None else id(self)

    def __iter__(self) -> Any:
        real = object.__getattribute__(self, "_real")
        if real is None:
            raise TypeError(f"{object.__getattribute__(self, '_kind').__name__!r} object is not initialised")
        return iter(real)

    def _built(self, action: str) -> Any:
        """The built instance ``copy`` and ``pickle`` act on."""
        real = object.__getattribute__(self, "_real")
        if real is None:
            raise TypeError(f"cannot {action} {object.__getattribute__(self, '_kind').__name__!r} object: "
                            "it is not initialised")
        return real

    def __copy__(self) -> Any:
        return copy.copy(_Standin._built(self, "copy"))

    def __deepcopy__(self, memo: dict) -> Any:
        return copy.deepcopy(_Standin._built(self, "copy"), memo)

    def __reduce_ex__(self, protocol: Any) -> Any:
        return _Standin._built(self, "pickle").__reduce_ex__(protocol)

    def __reduce__(self) -> Any:
        return _Standin._built(self, "pickle").__reduce__()


def _standin_class(kind: type) -> type:
    made = kind.__dict__.get(_STANDIN)
    if made is None:
        made = _StandinMeta(kind.__name__, (_Standin,), {
            "__slots__": (), "__module__": kind.__module__, "__qualname__": kind.__qualname__,
            "__doc__": kind.__doc__, "__protocore_kind__": kind})
        setattr(kind, _STANDIN, made)
    return made


#: CPython 3.12: ``PyFrame_LocalsToFast`` as ``(frame, clear)``, which writes the locals of a frame back
#: after a change (made by ``_prepare_frames``, when the first class with an ``__init__`` of its own is made).
#: From 3.13 the locals of a frame are a view of it, and a write reaches the frame itself.
_WRITE_BACK: Any = None


def _prepare_frames() -> None:
    """Make what ``_rebind`` writes a frame's locals with, when a class with an ``__init__`` of its own is made.

    Before 3.13 that is ``ctypes``, which is loaded here, once, and not by the first construction, and
    which a class that is made without it is refused for: the call of ``super().__init__()`` could not
    give the body its instance, and ``type(self) is Cls`` would be false there, with no word of it
    (``UnbuiltError`` at the class, naming ``ctypes``)."""
    global _WRITE_BACK
    if sys.version_info >= (3, 13) or _WRITE_BACK is not None:
        return
    try:
        import ctypes

        _WRITE_BACK = ctypes.PYFUNCTYPE(None, ctypes.py_object, ctypes.c_int)(("PyFrame_LocalsToFast", ctypes.pythonapi))
    except (ImportError, AttributeError, OSError) as error:
        raise _unbuilt(
            "a class with an __init__ of its own cannot be made on this interpreter: before Python 3.13 the call "
            "of super().__init__() gives the body its built instance by writing the locals of its frames back "
            f"(PyFrame_LocalsToFast through ctypes), and ctypes is not available ({error}) (area types)") from None


def _bound(frame: Any, standin: Any, real: Any) -> None:
    """Make ``real`` the value of each local of ``frame`` (a variable of the function, an
    argument, a cell) that holds ``standin``."""
    # One look at the locals: before 3.13 each look makes the dictionary again from the frame.
    scope = frame.f_locals
    names = [name for name, value in scope.items() if value is standin]
    if not names:
        return
    for name in names:
        scope[name] = real
    if _WRITE_BACK is not None:
        # Before the locals of a frame were a view of it (a dictionary's copy), a change is written back.
        _WRITE_BACK(frame, 0)


def _below_the_body(origin: Any) -> list | None:
    """The frames of the thread that runs the body of a class's ``__init__``, from the one that waits to
    ``origin`` (the ``_initialise`` frame of the body, not it): what a call of ``super().__init__()`` from
    another thread has on its stack besides its own. ``None`` where no thread has ``origin`` on its stack."""
    here = threading.get_ident()
    tops = sys._current_frames()
    top = frame = None
    try:
        for ident, top in tops.items():
            if ident == here:
                continue
            found: list = []
            frame = top
            while frame is not None and frame is not origin:
                found.append(frame)
                frame = frame.f_back
            if frame is not None:
                return found
        return None
    finally:
        # The stack of this very thread is among them: no frame may hold the dictionary that holds it.
        tops.clear()
        top = frame = None


def _rebind(standin: Any, real: Any) -> None:
    """The instance ``super().__init__()`` built is ``self`` of the frames the call came
    from, from the one that made it up to the ``__init__`` the constructor ran (a body that
    keeps ``self`` in a local or a closure of such a frame has the instance).

    The frames are found from the one that made the call up to the ``_initialise`` frame of this
    stand-in (``_origin``, the one that runs its body: not the nearest ``_initialise``, which may be
    another construction's), however many they are. A call made on another thread (a body that starts one and
    waits for it) has no such frame above it, so its own frames are given the instance, and the frames of the
    thread that waits are found from that thread's stack down to ``_origin``. Where no stack has it
    (a body that runs in a greenlet and a call made in another one), the frames are not found, and a
    ``RuntimeWarning`` says so."""
    origin = object.__getattribute__(standin, "_origin")
    if origin is None:
        # No body is running: a stand-in that outlived it, and has no frames to give the instance to.
        return
    frames = []
    # Up from the ``__init__`` of the native model (``_install_init``) that called ``_shim_init``.
    frame = sys._getframe(3)
    while frame is not None and frame is not origin:
        frames.append(frame)
        frame = frame.f_back
    lost = False
    if frame is None:
        below = _below_the_body(origin)
        if below is None:
            lost = True
        else:
            frames.extend(below)
    failed = 0
    for frame in frames:
        try:
            _bound(frame, standin, real)
        except Exception:  # noqa: BLE001 - a frame that cannot be changed keeps the stand-in, which forwards
            failed += 1
    if failed or lost:
        name = object.__getattribute__(standin, "_kind").__name__
        what = (f"{failed} frame(s) of the __init__ of {name} could not be given the built instance and "
                if failed else f"the frames of the __init__ of {name} were not found (the call of "
                "super().__init__() was made where its body's stack does not lead to: another greenlet), "
                "so the frames of the body ")
        warnings.warn(
            f"{what}still hold the stand-in, which forwards to the instance but is not it "
            "(type(self) is not the class there)", RuntimeWarning, stacklevel=4)


def _hand_over(kind: type, real: Any, put: dict) -> None:
    """What was written to the stand-in's own dictionary (``object.__setattr__`` through a reference kept from
    before the call), given to the instance when the body returns.

    The pin has one object, so the later of two writes of a name wins; here the one through the kept
    reference is given last, whenever it was made. Neither dictionary says when a write was made, and a
    name that is not a field and is in both was written through both (a field has the call's value in
    the instance's dictionary already): that is said, as the one case the order of which is not the pin's."""
    held = real.__dict__
    fields = kind.model_fields
    clash = sorted(name for name, value in put.items() if name in held and held[name] is not value and name not in fields)
    held.update(put)
    if clash:
        warnings.warn(
            f"{kind.__name__}: {', '.join(clash)} written through self and through a reference kept from before "
            "super().__init__() while the body ran: the write through the kept reference stands, not the later "
            "of the two (which came later cannot be told here)", RuntimeWarning, stacklevel=3)


def _initialise(kind: type, args: tuple, data: dict, skip: bool) -> Any:
    """What ``Pydantic`` does for a class with an ``__init__`` of its own: the body runs first,
    and ``super().__init__(**data)`` validates ``data`` and builds the instance.

    The body runs on a stand-in (``_Standin``) that becomes the built instance
    at that call (``self`` of the body is the instance from then on); the instance is what
    the constructor returns."""
    standin = object.__new__(_standin_class(kind))
    _Standin.__init__(standin, kind)
    held = sys.getrefcount(standin)
    init = inspect.getattr_static(kind, "__init__")
    init = getattr(init, "__protocore_init__", init)
    # The frame that runs the body: what ``_rebind`` goes up to (it holds the stand-in, and is let go of below).
    object.__setattr__(standin, "_origin", sys._getframe())
    try:
        init(standin, *args, **data)
    finally:
        object.__setattr__(standin, "_origin", None)
    real = object.__getattribute__(standin, "_real")
    if real is None:
        raise _unbuilt(
            f"{kind.__name__}.__init__ returned without calling super().__init__(): a native model is built "
            "whole by that call, and there is no empty instance to hand back (area types)")
    # A reference to the stand-in kept from before the call: what it was given with ``object.__setattr__``
    # after the call is the instance's, and so is what it is given after the body.
    put = object.__getattribute__(standin, "__dict__")
    if put:
        _hand_over(kind, real, put)
    if sys.getrefcount(standin) > held:
        object.__setattr__(standin, "__dict__", real.__dict__)
    if skip:
        _track(real)
    return real


def _same_given(made: Any, other: Any) -> bool:
    """Whether ``other``, built from some input, states the same fields with the same values as ``made``."""
    try:
        given = other.model_fields_set
        return given == made.model_fields_set and all(getattr(other, name) == getattr(made, name) for name in given)
    except Exception:  # noqa: BLE001 - values that do not compare are not the same
        return False


def _shim_init(self: Any, native: type, args: tuple, data: dict) -> None:
    """``super().__init__(**data)`` of a class with an ``__init__`` of its own.

    It is the native model's ``__init__``, which ``type.__call__`` runs after
    every constructor of a native class too: there it does nothing."""
    # The native model's own ``__init__`` answers what ``type.__call__`` runs after every constructor of a
    # native class before it gets here (``_install_init``); what is left of such a call is a class that has
    # an ``__init__`` of its own through a Python base, and the calls of ``super().__init__()``.
    held = type(self).__dict__
    if "__protocore_kind__" in held:
        if args:
            raise TypeError(f"BaseModel.__init__() takes 1 positional argument but {len(args) + 1} were given")
        kind = object.__getattribute__(self, "_kind")
        if object.__getattribute__(self, "_real") is None:
            built, _ = kind.__dict__[_CUSTOM]
            made = built(kind, **data)
            put = object.__getattribute__(self, "_before")
            for name, value in put.items():
                setattr(made, name, value)
            put.clear()
            # What the body put in the stand-in's own dictionary is dropped by the call, as on the pin
            # (a dictionary the body asked for before keeps what it had).
            if object.__getattribute__(self, "__dict__"):
                object.__setattr__(self, "__dict__", {})
            object.__setattr__(self, "_real", made)
            _rebind(self, made)
            return
        self = object.__getattribute__(self, "_real")
    elif _CUSTOM not in held:
        # A native model, or a subclass with no ``__init__`` of its own, built
        # by its constructor: what ``type.__call__`` runs next does nothing.
        return
    if args:
        raise TypeError(f"BaseModel.__init__() takes 1 positional argument but {len(args) + 1} were given")
    kind = type(self)
    built, post_init = kind.__dict__[_CUSTOM]
    # Pydantic validates the input into the same object again; the built instance is not filled in
    # twice, so what the input makes is compared with it: the same fields, the same values.
    token = _QUIET.set(True)
    try:
        other = built(kind, **data)
    finally:
        _QUIET.reset(token)
    if not _same_given(self, other):
        raise _unbuilt(
            f"{kind.__name__}.__init__ called super().__init__() again with other values: the native "
            f"{native.__name__} is built whole by the first call and cannot be initialised again with "
            "other values (area types)")
    if post_init:
        self.model_post_init(None)


#: The classes with an ``__init__`` of their own that are alive, by the native model each derives from: the weak
#: references to them, which are what counts them (a reference leaves the set when its class is freed).
_USERS: dict[type, set] = {}
#: Held by what counts a class (``_watch``) and what gives the native model its ``__init__`` (``_install_init``)
#: together, and by what takes it off (``gone``). It is re-entrant: a class is freed by the cyclic collector, which
#: runs wherever the interpreter allocates, in the thread that holds the lock too.
_LOCK = threading.RLock()


def _watch(cls: type, native: type) -> None:
    """Count ``cls``, and take the ``__init__`` ``_install_init`` gave ``native`` off it when the last class
    with an ``__init__`` of its own over it is freed: the constructors of the native class cost what they did
    before.

    A class is counted *before* ``_install_init`` makes sure the native model has the ``__init__`` (see
    ``_custom_init``), and by adding a reference to a set, one step: a dead class that the collector frees
    at any point between the two, or on another thread, finds the new class counted and keeps the
    ``__init__``; counted after, it would have taken it off a class that has just been counted."""

    def gone(ref: Any) -> None:
        try:
            with _LOCK:
                users = _USERS.get(native)
                if users is None:
                    return
                users.discard(ref)
                if users:
                    return
                # The empty set stays in ``_USERS``: ``_watch`` may hold it already (it took it, and has not
                # yet added the new class's reference to it), and a set taken out of ``_USERS`` here would
                # take that reference to nothing that counts it. ``_install_init``, which runs after
                # ``_watch``, finds the shim off and puts it back.
                if getattr(native.__dict__.get("__init__"), "__protocore_shim__", False):
                    del native.__init__
        except Exception:  # noqa: BLE001 - the interpreter is shutting down: nothing is left to take off
            return

    with _LOCK:
        _USERS.setdefault(native, set()).add(weakref.ref(cls, gone))


def _install_init(native: type) -> None:
    """Give the native model the ``__init__`` ``super().__init__(**data)`` reaches, as the pin's
    ``BaseModel`` has, when the first class with an ``__init__`` of its own is made: no class's
    bases change, and a process with no such class keeps the native constructors as they are
    (and gets them back when the last such class is freed, ``_watch``)."""
    if getattr(native.__dict__.get("__init__"), "__protocore_shim__", False):
        return

    def __init__(self, /, *args, **data):
        # ``type.__call__`` runs it after every constructor of the native class and of its subclasses
        # that have no ``__init__`` of their own: there it does nothing, and the class says so by
        # having this very function for its ``__init__`` (a lookup in the type's cache, one comparison).
        if type(self).__init__ is __init__:
            return
        _shim_init(self, native, args, data)

    __init__.__protocore_shim__ = True  # type: ignore[attr-defined]
    __init__.__qualname__ = "BaseModel.__init__"
    native.__init__ = __init__


def _unbound(cls: type, name: str) -> Any:
    """The classmethod ``name`` ``cls`` has, as a function of the class it is called on, without
    the ``__init__`` call a base with an ``__init__`` of its own makes (its ``built``)."""
    raw = inspect.getattr_static(cls, name)
    if isinstance(raw, classmethod):
        return getattr(raw.__func__, "__protocore_built__", raw.__func__)
    return lambda kind, *args, **kwargs: raw.__get__(None, kind)(*args, **kwargs)


def _custom_init(cls: type, native: type, post_init: bool) -> None:
    """A class with an ``__init__`` of its own: the body runs first (on a stand-in), and
    ``super().__init__(**data)`` builds the instance and calls ``model_post_init``."""
    _prepare_frames()
    # Counted first, and the two under one lock: see ``_watch``.
    with _LOCK:
        _watch(cls, native)
        _install_init(native)
    built = cls.__dict__["__new__"]
    setattr(cls, _CUSTOM, (built, post_init))
    own_init = cls.__init__
    if not hasattr(own_init, "__protocore_init__"):
        user = own_init

        @functools.wraps(user)
        def __init__(self, *args, **data):
            # ``type.__call__`` calls it after the constructor, which ran the
            # body already; called on an instance by hand, the body runs on it.
            entry = _BUILT.get(id(self))
            if entry is not None and entry[0]() is self:
                del _BUILT[id(self)]
                return None
            return user(self, *args, **data)

        __init__.__protocore_init__ = user  # type: ignore[attr-defined]
        cls.__init__ = __init__

    def __new__(kind, /, *args, **data):
        return _initialise(kind, args, data, True)

    validate = _unbound(cls, "model_validate")
    validate_json = _unbound(cls, "model_validate_json")

    def again(kind, made, mode, context):
        # The model's ``after`` validators wrap the whole validation, the
        # class's __init__ included: they run once more on what it made.
        after = kind.__dict__.get(_AFTER)
        return made if after is None else after[0](kind, made, mode, context)

    def model_validate(kind, obj, *, context=None, **options):
        if not isinstance(obj, dict) or isinstance(obj, kind):
            return validate(kind, obj, context=context, **options)
        _validation_options(kind, native, "model_validate", _VALIDATE_OPTIONS, options)
        # Pydantic calls the class's __init__ with the input; the context
        # does not reach it, so it does not reach model_post_init either.
        return again(kind, _initialise(kind, (), dict(obj), False), "python", context)

    def model_validate_json(kind, json_data, *, context=None, **options):
        try:
            data = _read_json(json_data)
        except (TypeError, ValueError, RecursionError):
            data = None
        if not isinstance(data, dict):
            return validate_json(kind, json_data, context=context, **options)
        _validation_options(kind, native, "model_validate_json", _VALIDATE_JSON_OPTIONS, options)
        return again(kind, _initialise(kind, (), data, False), "json", context)

    model_validate.__protocore_built__ = validate  # type: ignore[attr-defined]
    model_validate_json.__protocore_built__ = validate_json  # type: ignore[attr-defined]
    cls.__new__ = __new__
    cls.model_validate = classmethod(model_validate)
    cls.model_validate_json = classmethod(model_validate_json)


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
        if post_init and not _QUIET.get():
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
    custom = _has_custom_init(cls)
    if not own and not parents and decorators is None:
        cls.model_fields = inherited
        _naming_constructor(cls, native, post_init)
        if custom:
            _custom_init(cls, native, post_init)
        return
    module = __import__(cls.__module__, fromlist=["_"])
    namespace = {**vars(module), **_defining_locals()}
    definitions: dict[str, Any] = {}
    factories: dict[str, Any] = {}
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
        info = default if isinstance(default, FieldInfo) else pydantic.Field(default)
        if info.default_factory is not None and info.default_factory_takes_validated_data:
            # Made with a factory that reads the native fields as well (``_with_native_data``).
            info = copy.copy(info)
            factories[name] = info.default_factory
            _set_factory(info, _with_native_data(info.default_factory))
        definitions[name] = (hint, info)
    # Named as the class, so the errors it raises (a refusal of a value, a
    # model not fully defined) name the class, as Pydantic's would.
    shadow = pydantic.create_model(
        cls.__name__, __base__=parents[0] if parents else None, __module__=cls.__module__,
        **definitions)
    if deferred:
        setattr(shadow, _DEFERRED, namespace)
        shadow.model_rebuild(_types_namespace=namespace, raise_errors=False)
    for name, factory in factories.items():
        # The field states the factory its class declares.
        _set_factory(shadow.model_fields[name], factory)
    cls.__protocore_fields__ = shadow
    _wire(cls, native, shadow, decorators, post_init, inherited)
    if custom:
        _custom_init(cls, native, post_init)


def _set_factory(info: Any, factory: Any) -> None:
    """``info``'s default factory, as the attributes a copy of it is made from state it too."""
    info.default_factory = factory
    attributes = getattr(info, "_attributes_set", None)
    if isinstance(attributes, dict) and "default_factory" in attributes:
        info._attributes_set = {**attributes, "default_factory": factory}


def _with_native_data(factory: Any) -> Any:
    """``factory`` (which takes the validated data) handed the native fields' values too,
    which come before the class's own on the pin; ``None`` while they are refused."""
    def with_native_data(data: dict) -> Any:
        native_values = _NATIVE_VALUES.get()
        if native_values is None:
            return factory(data)
        if native_values is False:
            return None
        return factory({**native_values, **data})

    return with_native_data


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
#: The key ``before`` hands the lines the fields' validators raised under.
_ERRORS = object()
#: The values of the native fields while a subclass's own fields are validated (``False``: refused).
_NATIVE_VALUES: contextvars.ContextVar = contextvars.ContextVar("protocore_native_values", default=None)


def _refusal(kind: type, mode: str, names: list, mine: dict, rest: dict, found: Any, refused: list,
             whole: Any) -> Any:
    """The one ``ValidationError`` of an input some fields refused: the lines of the fields'
    validators, of the native fields' types and of the subclass's own, in the order of the
    fields, and a ``default_factory_not_called`` for each field omitted whose default factory
    takes the validated data after a line.

    Pydantic validates the fields in order and lists every refusal; here the
    validators run first, the native class reads the fields next and the
    subclass's own fields' model last, so the lines are put in order again.
    """
    import pydantic_core

    lines, errored = found[:2] if found else ([], frozenset())
    out = list(lines)
    for error in refused:
        for line in error.errors(include_url=False):
            where = line["loc"]
            if line["type"] == "default_factory_not_called":
                continue
            if line["type"] == "missing" and len(where) == 1 and where[0] in errored:
                continue
            kept = {key: line[key] for key in ("type", "loc", "input", "ctx") if key in line}
            if line["type"] == "missing" and len(where) == 1:
                # The input of a missing field is the whole input, as given.
                kept["input"] = whole
            out.append(kept)

    def place(line: dict) -> int:
        where = line["loc"]
        return names.index(where[0]) if where and where[0] in names else len(names)

    out.sort(key=place)
    given = set(mine) | set(rest)
    for position, name in enumerate(names):
        info = kind.model_fields.get(name)
        if name in given or info is None or not getattr(info, "default_factory_takes_validated_data", False):
            continue
        if any(place(line) < position for line in out):
            out.append({"type": "default_factory_not_called", "loc": (name,), "input": pydantic_core.PydanticUndefined})
    out.sort(key=place)
    return pydantic_core.ValidationError.from_exception_data(kind.__name__, out, input_type=mode)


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
        original = dict(data)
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
        # Fields a validator of theirs refused: the lines are the validators',
        # and the fields' types are not asked.
        errored: set[str] = set()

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
                errored.add(field)
                continue
            validated[field] = result
            if all(d.info.mode == "before" for d in chain):
                data[field] = result
            else:
                data[field] = typed["value"] if "value" in typed else result
                exact[field] = result
        data[_EXACT] = (exact, ran)
        if errors:
            # Not raised yet: the fields' types are asked too, and one error
            # lists every field's lines in order (``_refusal``).
            for field in errored:
                data.pop(field, None)
            data[_ERRORS] = (errors, frozenset(errored), original)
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


def _read_json(json_data: Any) -> Any:
    """The document of ``json_data`` as Pydantic reads it: ``str``, or ``bytes`` and ``bytearray`` that are UTF-8
    (``json.loads`` would also take UTF-16 and UTF-32); a ``TypeError`` or ``ValueError`` for any other input.

    It is read by the reader the reference reads it with (``pydantic_core.from_json``, jiter): the same
    nesting limit (a document nested deeper than 200 is refused, not read to the interpreter's recursion
    limit, where ``json.loads`` gives up with a ``RecursionError``), the same numbers and the same refusals."""
    from pydantic_core import from_json

    if isinstance(json_data, (bytes, bytearray)):
        json_data = bytes(json_data).decode("utf-8")
    elif not isinstance(json_data, str):
        raise TypeError(type(json_data).__name__)
    return from_json(json_data)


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
    after_init = post_init
    import json as _json

    import pydantic_core

    steps, decorated_dump = _decorated(infos, cls, native, shadow) if infos is not None else (None, None)
    factories = any(info.default_factory_takes_validated_data for info in shadow.model_fields.values())

    def build(kind: type, data: Any, found: Any = None, mode: str = "python") -> Any:
        mine, rest = _split(shadow, _as_mapping(data))
        _complete(shadow)
        refused = []
        try:
            made = native.__new__(kind, **rest)
        except pydantic_core.ValidationError as error:
            made = None
            refused.append(error)
        # A default factory of the subclass's own fields that takes the
        # validated data reads the native fields' too, as on the pin.
        token = _NATIVE_VALUES.set(
            False if made is None else {name: getattr(made, name) for name in native.model_fields}) \
            if factories else None
        try:
            extra = shadow(**mine)
        except pydantic_core.ValidationError as error:
            extra = None
            refused.append(error)
        finally:
            if token is not None:
                _NATIVE_VALUES.reset(token)
        if refused or found:
            raise _refusal(kind, mode, [*native.model_fields, *shadow.model_fields], mine, rest, found, refused,
                           found[2] if found else data)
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
        # An instance built to be compared (``_shim_init``) does not call ``model_post_init``.
        post_init = after_init and not _QUIET.get()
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
                found = item.pop(_ERRORS, None) if isinstance(item, dict) else None
                return after(kind, build(kind, item, found, mode), mode, rebuild, context, exact, ran, post_init)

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
        try:
            data = _read_json(json_data)
        except (TypeError, ValueError, RecursionError):
            # Not JSON text the reference reads (a number, text that is not JSON, bytes that are not
            # UTF-8): the native class refuses it as the reference does, naming the class.
            native.__dict__["model_validate_json"].__get__(None, kind)(json_data)
            raise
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

    if steps is not None:
        setattr(cls, _AFTER, (steps[3],))
    cls.__new__ = __new__
    cls.model_validate = classmethod(model_validate)
    cls.model_validate_json = classmethod(model_validate_json)
    cls.model_dump = model_dump
    cls.model_dump_json = model_dump_json
    cls.model_json_schema = classmethod(model_json_schema)
    cls.model_construct = classmethod(model_construct)
    cls.model_fields = {**(inherited if inherited is not None else native.model_fields), **shadow.model_fields}
