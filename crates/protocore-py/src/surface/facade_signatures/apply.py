# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The pin's signatures on the extension's callables, run once when the extension loads.

``apply(callables, class_keys, classes)`` takes the tables
``export/scripts/gen_pin_signatures.py`` writes: the rows of the functions
and methods and the names of the classes (``callables.json``), and the
classes' rows (``classes.json``), read on first use:

* a class (``classes``, a callable returning its rows when first needed)
  gets a ``__signature__`` that is built from its row on the first
  ``inspect.signature`` of it - nothing is parsed or built at import. The
  attribute answers for the class itself only; a host's subclass reads its
  own signature as before.
* a function or a method the pin declares ``async`` becomes a Python
  function over the native one: a coroutine function
  (``inspect.markcoroutinefunction``) that returns the native awaitable, or
  an async generator that yields what the native iterator yields. Either
  carries the pin's ``__signature__``, so ``inspect`` and
  ``mock.create_autospec`` read it as the pin's (``AsyncMock`` for it). A
  plain function or method that reads ``(*args, **kwargs)`` gets a plain
  forwarding function with the pin's signature.

The object is replaced in every namespace of ``protocore._rs`` that holds
it, so the facade, which imports from those namespaces, binds the
replacement.
"""

import ast
import importlib
import inspect
import re
import sys

_DOTTED = re.compile(r"\b([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)+)")


class _Text:
    """An annotation or default the table states as text: reads as that text."""

    __slots__ = ("text",)

    def __init__(self, text):
        self.text = text

    def __repr__(self):
        return self.text


def _evaluated(text, module):
    """The object the pin's annotation text names, or the text when it does not resolve."""
    namespace = dict(vars(sys.modules[module])) if module in sys.modules else {}
    for dotted in _DOTTED.findall(text):
        parts = dotted.split(".")
        for end in range(len(parts) - 1, 0, -1):
            try:
                importlib.import_module(".".join(parts[:end]))
            except Exception:
                continue
            break
        head = parts[0]
        if head not in namespace and head in sys.modules:
            namespace[head] = sys.modules[head]
    try:
        return eval(text, namespace)  # noqa: S307 - the pin's own annotation text
    except Exception:
        return _Text(text)


def _annotation(spec, module):
    if spec is None:
        return inspect.Parameter.empty
    form, text = spec
    if form == "str":
        return text
    return _evaluated(text, module)


def _default(spec):
    if spec is None:
        return inspect.Parameter.empty
    form, value = spec
    if form == "lit":
        return ast.literal_eval(value)
    if form == "ref":
        module, _, qualname = value.partition(":")
        found = importlib.import_module(module)
        for part in qualname.split("."):
            found = getattr(found, part)
        return found
    return _Text(value)


def _signature(row, module):
    params = [
        inspect.Parameter(
            name,
            inspect._ParameterKind(kind),
            default=_default(default),
            annotation=_annotation(annotation, module),
        )
        for name, kind, annotation, default in row["params"]
    ]
    return inspect.Signature(params, return_annotation=_annotation(row["ret"], module), __validate_parameters__=False)


class _ClassSignature:
    """``__signature__`` of one class, built on first use."""

    __slots__ = ("key", "owner", "rows", "built")

    def __init__(self, key, owner, rows):
        self.key = key
        self.owner = owner
        self.rows = rows
        self.built = None

    def __get__(self, obj, owner=None):
        if obj is not None or owner is not self.owner:
            raise AttributeError("__signature__")
        if self.built is None:
            module = self.key.partition(":")[0]
            self.built = _signature(self.rows()[self.key], module)
        return self.built


def _forwarding(native, row, module, qualname):
    """A Python function over ``native`` with the pin's signature and nature."""
    if row["async"] == "ag":

        async def function(*args, **kwargs):
            inner = native(*args, **kwargs)
            try:
                async for item in inner:
                    yield item
            finally:
                close = getattr(inner, "aclose", None)
                if close is not None:
                    await close()

    else:

        def function(*args, **kwargs):
            return native(*args, **kwargs)

        if row["async"] == "co":
            inspect.markcoroutinefunction(function)
    function.__name__ = qualname.rpartition(".")[2]
    function.__qualname__ = qualname
    function.__module__ = module
    function.__doc__ = getattr(native, "__doc__", None)
    function.__signature__ = _signature(row, module)
    # Read by export/scripts/gen_pin_signatures.py: put here from the table;
    # and the native object it stands for, which a check for a method the
    # host replaced takes as the class's own.
    function.__protocore_pin_signature__ = True
    function.__protocore_native__ = native
    return function


def lazy_rows(text):
    """The rows of ``text`` (JSON), parsed on the first call."""
    parsed = []

    def rows():
        if not parsed:
            import json

            parsed.append(json.loads(text))
        return parsed[0]

    return rows


def _namespace(module):
    return "protocore._rs" if module == "protocore" else "protocore._rs." + module[len("protocore."):]


def apply(callables, class_keys, classes):
    """Put the table's signatures in place; returns ``(applied, missing)``."""
    namespaces = {name: mod for name, mod in list(sys.modules.items()) if name == "protocore._rs" or name.startswith("protocore._rs.")}
    replaced = {}
    applied = 0
    missing = []
    for key, row in callables.items():
        module, _, path = key.partition(":")
        holder = namespaces.get(_namespace(module))
        owner_name, _, member = path.rpartition(".")
        try:
            if not owner_name:
                native = getattr(holder, path)
                wrapper = _forwarding(native, row, module, path)
                replaced[id(native)] = (native, wrapper)
            else:
                owner = getattr(holder, owner_name)
                raw = inspect.getattr_static(owner, member)
                native = raw.__func__ if isinstance(raw, (staticmethod, classmethod)) else raw
                wrapper = _forwarding(native, row, module, path)
                if row["kind"] == "static":
                    wrapper = staticmethod(wrapper)
                elif row["kind"] == "classmethod":
                    wrapper = classmethod(wrapper)
                setattr(owner, member, wrapper)
        except Exception:
            missing.append(key)
            continue
        applied += 1
    if replaced:
        for mod in namespaces.values():
            for name, value in list(vars(mod).items()):
                hit = replaced.get(id(value))
                if hit is not None and hit[0] is value:
                    setattr(mod, name, hit[1])
    for key in class_keys:
        module, _, path = key.partition(":")
        holder = namespaces.get(_namespace(module))
        try:
            owner = getattr(holder, path)
            if not isinstance(owner, type) or "__signature__" in vars(owner):
                missing.append(key)
                continue
            owner.__signature__ = _ClassSignature(key, owner, classes)
        except Exception:
            missing.append(key)
            continue
        applied += 1
    return applied, missing
