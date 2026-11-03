# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The provider's ``_env``: the reference's ``SandboxedEnvironment``, rendering natively.

The reference provider keeps its Jinja2 environment as ``self._env``, and a
host that subclasses the provider reaches into it: it compiles a body of its
own with ``self._env.from_string(body)`` and renders it, parses a source with
``self._env.parse`` for ``jinja2.meta``, and reads a file through
``self._env.loader.get_source``. This module gives the native provider the
same attribute.

It is a real ``SandboxedEnvironment`` built with the reference's options and
the provider's allowlisted loader, so ``parse``, ``lex``, ``loader`` and the
syntax and filter checks of ``compile`` are Jinja2's own. What differs is
``from_string``: the source is compiled by Jinja2 first (a body the reference
refuses is refused here with the same exception) and then by the extension,
and the template it returns renders in the provider's own native environment
(its loader, filters, tests and sandbox), as a bundled template does. A
render raises what the reference's would: ``UndefinedError``,
``SecurityError``, ``TemplateNotFound`` and the rest of Jinja2's exceptions.

The native renderer does not read this object's ``globals``, ``filters`` or
``tests``; ``from_string`` with ``globals`` or a ``template_class`` is
refused rather than rendered without them.
"""
from __future__ import annotations

from typing import Any

import jinja2
from jinja2.sandbox import SandboxedEnvironment


class NativeTemplate:
    """A body checked by Jinja2 and rendered by the extension."""

    __slots__ = ("_body", "_environment", "_renderer")

    def __init__(self, environment: Any, renderer: Any, body: str) -> None:
        self._environment = environment
        self._renderer = renderer
        self._body = body

    def render(self, *args: Any, **kwargs: Any) -> str:
        """``Template.render``: the context is ``dict(*args, **kwargs)``."""
        return self._renderer.render(self._body, dict(*args, **kwargs), self._environment)


class NativePromptEnvironment(SandboxedEnvironment):
    """The reference's environment, whose ``from_string`` renders natively."""

    def __init__(self, loader: Any, renderer: Any) -> None:
        super().__init__(
            loader=loader,
            undefined=jinja2.StrictUndefined,
            autoescape=False,
            keep_trailing_newline=False,
            trim_blocks=True,
            lstrip_blocks=True,
        )
        self._native_renderer = renderer

    def from_string(  # type: ignore[override]
        self,
        source: str | jinja2.nodes.Template,
        globals: Any = None,  # noqa: A002 - Jinja2's own keyword
        template_class: Any = None,
    ) -> NativeTemplate:
        if globals or template_class is not None:
            raise TypeError(
                "the native prompt environment renders with the provider's own globals and template class; "
                "from_string(globals=..., template_class=...) is not supported"
            )
        if not isinstance(source, str):
            raise TypeError("the native prompt environment compiles a template from its source text only")
        # Jinja2's parse and compile checks, as the reference makes them.
        self.compile(source)
        self._native_renderer.check(source)
        return NativeTemplate(self, self._native_renderer, source)


# --------------------------------------------------------------------------
# How a template uses a value of its context
# --------------------------------------------------------------------------
#
# A member of a ``(str, Enum)`` class (or any subclass of ``str``/``int``/
# ``float`` that prints otherwise than its value or overrides a builtin
# method) answers operators with its value and printing with its own text,
# and a ``StrEnum``/``IntEnum`` member answers operators and printing with its
# value and ``.value``/``.name`` as a member. Natively such a value is either
# the Python object (printing, attributes, items and methods are Python's;
# the engine's operators do not see its value) or its value (operators and
# printing are Python's; it has no ``.value`` or ``.name``), and neither is
# the reference everywhere. So before a render whose context holds such a
# value, or a Python object that may hand one out, the provider reads the
# template for how it uses each expression that can produce one, and the
# conversion picks the form that answers every use as the reference does, or
# raises, naming the use, when no form does.

#: Filters that hand a string on as it is in Jinja2 (``soft_str``) and print
#: a host object with ``str()`` natively: the same text for the Python object.
#: (``upper`` and the like call the builtin method on a ``str`` subclass, so
#: they read its value.)
TEXT_FILTERS = frozenset({"string"})

#: Tests that do not read the value.
NEUTRAL_TESTS = frozenset({"defined", "undefined", "none"})

#: Filters that take the items out of what they filter, and use them as values.
ITERATING_FILTERS = frozenset({
    "sort", "first", "last", "min", "max", "unique", "list", "map", "select", "reject", "selectattr",
    "rejectattr", "groupby", "sum", "random", "batch", "slice", "dictsort", "items", "reverse",
})

#: Attributes an enumeration member has that its value does not.
MEMBER_ATTRIBUTES = frozenset({"value", "name"})

#: Methods of ``str`` whose arguments are formatted (their fields are looked
#: up on the object, and printed with ``str()`` / ``format()``).
FORMAT_METHODS = frozenset({"format", "format_map"})

_CACHE: dict[tuple[str, tuple[str, ...]], Any] = {}
_CACHE_LIMIT = 256


def _use(node: Any, chain: list[Any]) -> tuple[str, int, str]:
    """How the expression ``node`` is used, given its parents: ``(kind, line, what)``.

    ``neutral``: printed, joined with ``~``, tested for truth or definedness,
    ``|string`` - the same answer for the object and for its value;
    ``object``: ``.value`` / ``.name`` or the sandboxed ``.format`` read
    on it, formatted by ``str.format``, ``|pprint`` - the object answers as
    the reference (another attribute or an item answers the same on both:
    ``neutral``);
    ``opaque``: handed somewhere the analysis does not follow (a call, a
    literal list, a ``set``) - neither form is known to answer as the
    reference; ``value``: anything else - only the value answers as the
    reference. A ``set`` of a context name to another name is followed: the
    other name's uses are its.
    """
    from jinja2 import nodes

    child = node
    line = node.lineno
    for parent in reversed(chain):
        # The value flows through these unchanged: the parent's use is its own.
        if isinstance(parent, (nodes.And, nodes.Or)) or (
                isinstance(parent, nodes.CondExpr) and child is not parent.test):
            child = parent
            continue
        if isinstance(parent, nodes.Output):
            return ("neutral", line, "printed")
        if isinstance(parent, nodes.Concat):
            return ("neutral", line, "joined with ~")
        if isinstance(parent, (nodes.If, nodes.CondExpr)) and child is parent.test:
            return ("neutral", line, "tested for truth")
        if isinstance(parent, nodes.Not):
            return ("neutral", line, "tested for truth")
        if isinstance(parent, nodes.Test) and child is parent.node and parent.name in NEUTRAL_TESTS:
            return ("neutral", line, f"tested with 'is {parent.name}'")
        if isinstance(parent, nodes.Filter) and child is parent.node and parent.name in TEXT_FILTERS:
            return ("neutral", line, f"filtered with '{parent.name}'")
        if isinstance(parent, nodes.Getattr) and child is parent.node:
            # A member's own attributes and a string's sandboxed `format` are
            # the object's; any other attribute (a `str` method) is the same
            # on the object and on its value.
            if parent.attr in MEMBER_ATTRIBUTES or parent.attr in FORMAT_METHODS:
                return ("object", line, f"read as .{parent.attr}")
            return ("neutral", line, f"read as .{parent.attr}")
        if isinstance(parent, nodes.Getitem) and child is parent.node:
            return ("neutral", line, "indexed")
        if isinstance(parent, nodes.Keyword):
            child = parent
            continue
        if isinstance(parent, nodes.Call) and child is not parent.node:
            if isinstance(parent.node, nodes.Getattr) and parent.node.attr in FORMAT_METHODS:
                return ("object", line, f"formatted by str.{parent.node.attr}")
            return ("opaque", line, "passed to a call")
        if isinstance(parent, nodes.Filter) and child is parent.node and parent.name == "pprint":
            return ("object", line, "printed with 'pprint'")
        if isinstance(parent, (nodes.List, nodes.Tuple, nodes.Dict, nodes.Pair)):
            return ("opaque", line, "put in a list, tuple or dict the template builds")
        if isinstance(parent, (nodes.Assign, nodes.With, nodes.Macro, nodes.CallBlock)):
            return ("opaque", line, "assigned to a name the template sets")
        what = type(parent).__name__.lower()
        if isinstance(parent, nodes.Filter):
            what = f"filter '{parent.name}'"
        elif isinstance(parent, nodes.Test):
            what = f"test 'is {parent.name}'"
        elif isinstance(parent, nodes.Compare):
            what = "a comparison"
        return ("value", line, f"used by {what}")
    return ("neutral", line, "unused")


def _format_fields(text: str, line: int, found: dict[str, Any]) -> None:
    """The lookups of the replacement fields of a literal ``str.format`` string, as uses."""
    import _string
    import string

    try:
        fields = [(name, conversion, spec) for _, name, spec, conversion in string.Formatter().parse(text)
                  if name is not None]
        chains = [(list(_string.formatter_field_name_split(name)[1]), conversion, spec)
                  for name, conversion, spec in fields]
    except ValueError:
        return
    for parts, conversion, spec in chains:
        for index, (is_attr, key) in enumerate(parts):
            following = parts[index + 1] if index + 1 < len(parts) else None
            if following is not None and following[0] and following[1] in MEMBER_ATTRIBUTES:
                use = ("object", line, f"read as .{following[1]} in a str.format field")
            elif following is not None:
                use = ("neutral", line, "looked up in a str.format field")
            elif conversion == "r":
                use = ("object", line, "printed with !r in a str.format field")
            else:
                use = ("neutral", line, "printed in a str.format field")
            if is_attr:
                found["attrs"].setdefault(key, []).append(use)
            else:
                found["item"].append(use)


def context_uses(env: Any, source: str, names: list[str]) -> dict[str, Any] | None:
    """Every use, in ``source`` and the templates it includes, of what may be such a value.

    ``names``: each of these context names; ``attrs``: every ``x.attr``, by
    the attribute's name; ``item``: every ``x[key]``; ``iter``: every use of a
    ``for`` loop's variables, and the filters that take items out. A use is
    what :func:`_use` says. ``None`` when the template cannot be read here
    (it does not parse, or includes a template by a computed name).
    """
    key = (source, tuple(names))
    if key in _CACHE:
        return _CACHE[key]
    found: dict[str, Any] = {"names": {name: [] for name in names}, "attrs": {}, "item": [], "iter": []}
    result = found if _uses(env, source, set(names), set(), found) else None
    if len(_CACHE) >= _CACHE_LIMIT:
        _CACHE.clear()
    _CACHE[key] = result
    return result


def _uses(env: Any, source: str, names: set[str], seen: set[str], found: dict[str, Any]) -> bool:
    from jinja2 import nodes

    try:
        tree = env.parse(source)
    except jinja2.TemplateSyntaxError:
        return False
    included: list[Any] = []
    aliases: dict[str, str] = {}
    for assign in tree.find_all(nodes.Assign):
        if (isinstance(assign.target, nodes.Name) and isinstance(assign.node, nodes.Name)
                and (assign.node.name in names or assign.node.name in aliases)):
            aliases[assign.target.name] = aliases.get(assign.node.name, assign.node.name)

    def walk(node: Any, chain: list[Any], loop_names: frozenset[str]) -> None:
        here = chain + [node]
        for child in node.iter_child_nodes():
            if isinstance(child, nodes.Name) and child.ctx == "load":
                root = aliases.get(child.name, child.name)
                aliased = isinstance(node, nodes.Assign) and child is node.node and isinstance(
                    node.target, nodes.Name) and node.target.name in aliases
                if root in names and not aliased:
                    found["names"][root].append(_use(child, here))
                if child.name in loop_names:
                    found["iter"].append(_use(child, here))
            elif isinstance(child, nodes.Getattr):
                found["attrs"].setdefault(child.attr, []).append(_use(child, here))
            elif isinstance(child, nodes.Getitem):
                found["item"].append(_use(child, here))
            elif isinstance(child, nodes.Filter) and child.name in ITERATING_FILTERS:
                found["iter"].append(("value", child.lineno, f"taken out by filter '{child.name}'"))
            elif (isinstance(child, nodes.Call) and isinstance(child.node, nodes.Getattr)
                  and child.node.attr in FORMAT_METHODS and isinstance(child.node.node, nodes.Const)
                  and isinstance(child.node.node.value, str)):
                _format_fields(child.node.node.value, child.lineno, found)
            if isinstance(child, nodes.Filter) and child.name == "join":
                found["iter"].append(("neutral", child.lineno, "joined by filter 'join'"))
            if isinstance(child, (nodes.Include, nodes.Import, nodes.FromImport)) and getattr(
                    child, "with_context", True):
                included.append(child)
            inner = loop_names
            if isinstance(child, nodes.For):
                targets = [child.target, *child.target.find_all(nodes.Name)]
                inner = loop_names | {n.name for n in targets if isinstance(n, nodes.Name)}
            walk(child, here, inner)

    walk(tree, [], frozenset())
    for node in included:
        if not isinstance(node.template, nodes.Const) or not isinstance(node.template.value, str):
            return False
        name = node.template.value
        if name in seen:
            continue
        seen.add(name)
        try:
            text = env.loader.get_source(env, name)[0]
        except jinja2.TemplateNotFound:
            continue
        if not _uses(env, text, names, seen, found):
            return False
    return True
