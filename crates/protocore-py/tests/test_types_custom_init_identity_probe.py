# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""What the body of a subclass's ``__init__`` can do with ``self``: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_custom_init_identity.py`` runs it on the
reference interpreter and on the wheel and compares.

The classes are at module level, so that ``pickle`` finds them in ``__main__``.
``After`` and its relations ask their questions after ``super().__init__()``,
``Before`` before it.
"""
from __future__ import annotations

import copy
import json
import pickle
import sys
import threading
import warnings
import weakref
from typing import Any

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

from protocore.contracts.types import Message

GOT: dict[str, Any] = {}
HELD: dict[str, Any] = {}
ALIASES: list[Any] = []
NEST: dict[str, Any] = {}
CLASH: dict[str, str] = {}


def failed(error: BaseException) -> str:
    return f"{type(error).__name__}: {str(error)[:70]}"


def weak(self: Any) -> Any:
    """Whether a weak reference to ``self`` is ``self``, or why none can be taken."""
    try:
        return weakref.ref(self)() is self
    except Exception as error:  # noqa: BLE001 - the answer is the error
        return failed(error)


def after(self: Any, cls: type, name: str) -> None:
    """The questions of the body after ``super().__init__()``, recorded under ``name``."""
    out: dict[str, Any] = {}
    HELD[name] = self
    out["type is class"] = type(self) is cls
    out["class"] = [type(self).__name__, self.__class__.__name__, isinstance(self, Message)]
    try:
        ref = weakref.ref(self)
        out["weakref"] = ref() is self
        out["weak dict"] = len(weakref.WeakValueDictionary({1: self})) == 1
    except Exception as error:  # noqa: BLE001 - the answer is the error
        out["weakref"] = failed(error)
    try:
        object.__setattr__(self, "_client", 7)
        out["object.__setattr__"] = [self._client, object.__getattribute__(self, "_client")]
    except Exception as error:  # noqa: BLE001
        out["object.__setattr__"] = failed(error)
    # What follows asks about the instance's dictionary, which holds the name either way.
    self.__dict__.setdefault("_client", 7)
    out["in __dict__"] = ["_client" in self.__dict__, "_client" in vars(self)]
    out["a field"] = self.role.value
    try:
        out["object.__getattribute__ of a private"] = object.__getattribute__(self, "_client")
    except Exception as error:  # noqa: BLE001
        out["object.__getattribute__ of a private"] = failed(error)
    try:
        copied = copy.copy(self)
        out["copy"] = [type(copied).__name__, copied == self, copied is self, getattr(copied, "_client", None)]
    except Exception as error:  # noqa: BLE001
        out["copy"] = failed(error)
    try:
        copied = copy.deepcopy(self)
        out["deepcopy"] = [type(copied).__name__, copied == self, copied is self]
    except Exception as error:  # noqa: BLE001
        out["deepcopy"] = failed(error)
    try:
        copied = pickle.loads(pickle.dumps(self))
        out["pickle"] = [type(copied).__name__, copied == self, copied is self]
    except Exception as error:  # noqa: BLE001
        out["pickle"] = failed(error)
    try:
        copied = self.model_copy()
        out["model_copy"] = [type(copied).__name__, copied == self]
    except Exception as error:  # noqa: BLE001
        out["model_copy"] = failed(error)
    out["repr"] = repr(self)[:12]
    out["eq itself"] = self == self
    out["dump"] = self.model_dump(exclude={"created_at"})["metadata"]
    GOT[name] = out


class After(Message):
    def __init__(self, **data):
        super().__init__(**data)
        after(self, After, "After")


class Mixin:
    def __init__(self, **data):
        super().__init__(**data)


class ViaMixin(Mixin, Message):
    def __init__(self, **data):
        super().__init__(**data)
        after(self, ViaMixin, "ViaMixin")


class Helped(Message):
    def __init__(self, **data):
        self._build(data)
        after(self, Helped, "Helped")

    def _build(self, data):
        super().__init__(**data)
        GOT["Helped helper"] = {"type is class": type(self) is Helped, "weakref": weak(self)}


class Closure(Message):
    def __init__(self, **data):
        who = lambda: self  # noqa: E731 - a closure over self made before the call
        alias = self
        super().__init__(**data)
        GOT["Closure"] = {"closure is self": who() is self, "closure type": type(who()) is Closure,
                          "alias is self": alias is self}
        HELD["Closure"] = self


class PreAttribute(Message):
    """A name put on ``self`` before ``super().__init__()``, read after it."""

    def __init__(self, **data):
        object.__setattr__(self, "_lost", 1)
        super().__init__(**data)
        GOT["PreAttribute"] = {"dropped by the call": getattr(self, "_lost", "missing")}


class Deep(Message):
    """``super().__init__()`` is called from far below the body: every frame on the way holds ``self``."""

    def __init__(self, **data):
        seen: list[bool] = []
        self._dive(300, data, seen)
        GOT["Deep"] = {"levels": len(seen), "type is class at every level": all(seen)}
        after(self, Deep, "Deep after")

    def _dive(self, left, data, seen):
        if left:
            self._dive(left - 1, data, seen)
        else:
            super().__init__(**data)
        seen.append(type(self) is Deep)


class ThreadedArgument(Message):
    """``super().__init__()`` is called on another thread, ``self`` handed to it as an argument; the body waits."""

    def __init__(self, **data):
        seen: dict[str, Any] = {}

        def work(obj):
            super(ThreadedArgument, obj).__init__(**data)
            seen["in the thread"] = type(obj) is ThreadedArgument

        worker = threading.Thread(target=work, args=(self,))
        worker.start()
        worker.join()
        GOT["ThreadedArgument"] = {"in the thread": seen.get("in the thread"),
                                   "in the body": type(self) is ThreadedArgument, "weakref": weak(self)}
        after(self, ThreadedArgument, "ThreadedArgument after")


class ThreadedClosure(Message):
    """The same, ``self`` a cell the thread's function and the body share."""

    def __init__(self, **data):
        seen: dict[str, Any] = {}

        def work():
            super(ThreadedClosure, self).__init__(**data)
            seen["in the thread"] = type(self) is ThreadedClosure

        worker = threading.Thread(target=work)
        worker.start()
        worker.join()
        GOT["ThreadedClosure"] = {"in the thread": seen.get("in the thread"),
                                  "in the body": type(self) is ThreadedClosure}
        after(self, ThreadedClosure, "ThreadedClosure after")


class Aliased(Message):
    """A reference to ``self`` taken before the call and kept: written through, after the call in the body
    and after the constructor returned, with ``object.__setattr__``."""

    def __init__(self, **data):
        ALIASES.append(self)
        super().__init__(**data)
        object.__setattr__(ALIASES[-1], "_in_the_body", 1)


class Outer(Message):
    """``super().__init__()`` of this body is called from the body of another class's ``__init__``, which a
    construction inside this body runs: an ``_initialise`` nearer than the one of this body is on the stack."""

    def __init__(self, **data):
        NEST["self"], NEST["data"] = self, data
        Inner(role="user")
        GOT["Outer"] = {"type is class after the inner construction": type(self) is Outer}
        after(self, Outer, "Outer after")


class Inner(Message):
    def __init__(self, **data):
        super(Outer, NEST["self"]).__init__(**NEST["data"])
        super().__init__(**data)


class Clash(Message):
    """The same name written through ``self`` and through a reference kept from before the call, in two orders."""

    def __init__(self, **data):
        ALIASES.append(self)
        super().__init__(**data)
        if CLASH["order"] == "kept first":
            object.__setattr__(ALIASES[-1], "_n", 1)
            self.__dict__["_n"] = 2
        else:
            self.__dict__["_n"] = 2
            object.__setattr__(ALIASES[-1], "_n", 1)


class Twice(Message):
    def __init__(self, **data):
        super().__init__(**data)
        try:
            super().__init__(**data)
            GOT["Twice"] = {"again with the same values": "ok", "type is class": type(self) is Twice}
        except Exception as error:  # noqa: BLE001
            GOT["Twice"] = {"again with the same values": failed(error)}


class Before(Message):
    def __init__(self, **data):
        out: dict[str, Any] = {}
        out["type is class"] = type(self) is Before
        out["type == class"] = type(self) == Before  # noqa: E721 - the question
        out["name"] = [type(self).__name__, type(self).__qualname__, type(self).__module__ == __name__]
        out["fields of the class"] = sorted(type(self).model_fields)[:3]
        out["isinstance of type(self)"] = [isinstance(self, type(self)), isinstance(Before.model_construct(role="user"), type(self)),
                                           issubclass(Before, type(self))]
        out["__dict__"] = dict(self.__dict__)
        try:
            object.__setattr__(self, "_pre", 5)
            out["object.__setattr__"] = [object.__getattribute__(self, "_pre"), self._pre, vars(self)]
        except Exception as error:  # noqa: BLE001
            out["object.__setattr__"] = failed(error)
        try:
            out["weakref"] = weakref.ref(self)() is self
        except Exception as error:  # noqa: BLE001
            out["weakref"] = failed(error)
        out["type(self)() is made"] = None
        HELD["Before self"] = self
        try:
            out["a field"] = self.role
        except AttributeError as error:
            out["a field"] = type(error).__name__
        GOT["Before"] = out
        super().__init__(**data)
        GOT["Before after"] = {"self is the stored": self is HELD["Before self"],
                               "type is class": type(self) is Before, "weakref": weak(self)}


def main() -> dict:
    out: dict[str, Any] = {}
    for cls in (After, ViaMixin, Helped, Closure, PreAttribute, Twice, Before, Deep, ThreadedArgument, ThreadedClosure,
                Outer):
        made = cls(role="user", content="x")
        key = "Before self" if cls is Before else cls.__name__
        if key in HELD:
            out[f"{cls.__name__}: made is self"] = HELD[key] is made
    made = Aliased(role="user", content="x")
    kept = ALIASES[-1]
    object.__setattr__(kept, "_after_the_constructor", 2)
    out["Aliased"] = {
        "written in the body": getattr(made, "_in_the_body", "missing"),
        "written after the constructor": getattr(made, "_after_the_constructor", "missing"),
        "seen through the reference": [getattr(kept, "_in_the_body", "missing"),
                                       getattr(kept, "_after_the_constructor", "missing")],
        "vars of the reference": sorted(name for name in vars(kept) if name.startswith("_after") or name.startswith("_in")),
        "same dictionary": kept.__dict__ is made.__dict__,
        "field through the reference": kept.role.value,
    }
    for order in ("kept first", "self first"):
        CLASH["order"] = order
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            made = Clash(role="user", content="x")
        out[f"Clash, {order}"] = [made.__dict__.get("_n"), sorted({w.category.__name__ for w in caught})]
    out["answers"] = dict(GOT)
    try:
        by_hand = After(role="user")
        by_hand.__init__(role="user")
        out["__init__ by hand, the same values"] = "ok"
    except Exception as error:  # noqa: BLE001
        out["__init__ by hand, the same values"] = failed(error)
    try:
        by_hand = After(role="user")
        by_hand.__init__(role="assistant")
        out["__init__ by hand, other values"] = ["ok", by_hand.role.value]
    except Exception as error:  # noqa: BLE001
        out["__init__ by hand, other values"] = type(error).__name__
    return out


if __name__ == "__main__":
    print(json.dumps(main(), sort_keys=True, default=repr))
