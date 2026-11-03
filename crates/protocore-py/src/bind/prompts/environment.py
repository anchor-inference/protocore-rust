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

The native renderer does not read this object's ``globals``, ``filters``,
``tests``, ``policies`` or options: once a host changes any of them (or the
loader), or calls ``from_string`` with ``globals`` or a ``template_class``,
the templates render with Jinja2, as the reference's do.
"""
from __future__ import annotations

from typing import Any

import jinja2
from jinja2.sandbox import SandboxedEnvironment


#: Options of a Jinja2 environment the native renderer has fixed to the
#: reference's: a host that sets one renders with Jinja2.
CUSTOMISING_ATTRIBUTES = frozenset({
    "block_start_string", "block_end_string", "variable_start_string", "variable_end_string",
    "comment_start_string", "comment_end_string", "line_statement_prefix", "line_comment_prefix",
    "trim_blocks", "lstrip_blocks", "newline_sequence", "keep_trailing_newline", "undefined", "finalize",
    "autoescape", "optimized", "intercepted_binops", "intercepted_unops", "is_async", "extensions", "globals",
    "filters", "tests", "policies", "loader",
})


class _Watched(dict):
    """A dict of the environment (``globals``, ``filters``, ``tests``,
    ``policies``) that marks the environment customised when it changes."""

    __slots__ = ("_owner",)

    def _touch(self) -> None:
        object.__setattr__(self._owner, "_native_customised", True)

    def __setitem__(self, key: Any, value: Any) -> None:
        self._touch()
        super().__setitem__(key, value)

    def __delitem__(self, key: Any) -> None:
        self._touch()
        super().__delitem__(key)

    def __ior__(self, other: Any) -> Any:
        self._touch()
        return super().__ior__(other)

    def clear(self) -> None:
        self._touch()
        super().clear()

    def pop(self, *args: Any) -> Any:
        self._touch()
        return super().pop(*args)

    def popitem(self) -> Any:
        self._touch()
        return super().popitem()

    def setdefault(self, key: Any, default: Any = None) -> Any:
        self._touch()
        return super().setdefault(key, default)

    def update(self, *args: Any, **kwargs: Any) -> None:
        self._touch()
        super().update(*args, **kwargs)


def _watched(owner: Any, items: dict[Any, Any]) -> _Watched:
    watched = _Watched(items)
    watched._owner = owner
    return watched


class NativeTemplate:
    """A body checked by Jinja2 and rendered by the extension.

    Any attribute of a Jinja2 ``Template`` other than ``render`` (``module``,
    ``generate``, ``blocks``, ...) is that of the body compiled by Jinja2,
    built on first use.
    """

    __slots__ = ("_body", "_compiled", "_environment", "_renderer")

    def __init__(self, environment: Any, renderer: Any, body: str) -> None:
        self._environment = environment
        self._renderer = renderer
        self._body = body
        self._compiled = None

    def _jinja(self) -> Any:
        if self._compiled is None:
            self._compiled = SandboxedEnvironment.from_string(self._environment, self._body)
        return self._compiled

    def __getattr__(self, name: str) -> Any:
        return getattr(self._jinja(), name)

    def render(self, *args: Any, **kwargs: Any) -> str:
        """``Template.render``: the context is ``dict(*args, **kwargs)``."""
        if self._environment.customised():
            return self._jinja().render(*args, **kwargs)
        return self._renderer.render(self._body, dict(*args, **kwargs), self._environment)


class NativePromptEnvironment(SandboxedEnvironment):
    """The reference's environment, whose ``from_string`` renders natively.

    A host that changes it - its ``globals``, ``filters``, ``tests`` or
    ``policies``, an option, the loader or the loader's allowlist - gets what
    the reference gives: the templates render with Jinja2 from then on
    (:meth:`customised`), here and in the provider's ``render``.
    """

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
        self._native_customised = False
        self.globals = _watched(self, self.globals)
        self.filters = _watched(self, self.filters)
        self.tests = _watched(self, self.tests)
        self.policies = _watched(self, self.policies)
        self._native_loader = loader
        self._native_ready = True

    def __setattr__(self, name: str, value: Any) -> None:
        if name in CUSTOMISING_ATTRIBUTES and self.__dict__.get("_native_ready"):
            object.__setattr__(self, "_native_customised", True)
        object.__setattr__(self, name, value)

    def customised(self) -> bool:
        """Whether the host changed anything the native renderer does not read."""
        if self._native_customised:
            return True
        loader = self._native_loader
        return bool(getattr(loader, "_changed", True))

    def from_string(  # type: ignore[override]
        self,
        source: str | jinja2.nodes.Template,
        globals: Any = None,  # noqa: A002 - Jinja2's own keyword
        template_class: Any = None,
    ) -> Any:
        if globals or template_class is not None or not isinstance(source, str) or self.customised():
            return SandboxedEnvironment.from_string(self, source, globals, template_class)
        # Jinja2's parse and compile checks, as the reference makes them.
        self.compile(source)
        self._native_renderer.check(source)
        return NativeTemplate(self, self._native_renderer, source)


def environment_loader(native: Any) -> Any:
    """The class ``_env`` builds its loader from: the native loader ``native``
    that is also a ``jinja2.FileSystemLoader``, as the reference's is (its
    ``get_source``, ``load`` and ``list_templates`` are the native class's)."""
    return type(native.__name__, (native, jinja2.FileSystemLoader), {
        "__module__": native.__module__,
        "__qualname__": native.__qualname__,
        "__doc__": native.__doc__,
    })


def reference_render(env: Any, name: str, file_name: str, context: dict[str, Any], inject_current_date: bool) -> str:
    """The reference provider's ``render`` over ``env``, for an environment
    the host customised (:meth:`NativePromptEnvironment.customised`)."""
    import datetime

    from jinja2.exceptions import SecurityError, TemplateSyntaxError, UndefinedError

    from protocore.contracts.prompts import PromptTemplateNotFoundError, PromptTemplateRenderError

    try:
        template = env.get_template(file_name)
    except TemplateSyntaxError as exc:
        raise PromptTemplateRenderError(f"template {name!r} ({file_name!r}) failed to parse: {exc}") from exc
    except jinja2.TemplateNotFound as exc:
        raise PromptTemplateNotFoundError(f"template file missing on disk: {file_name!r}") from exc
    ctx = dict(context)
    if inject_current_date and "current_date" not in ctx:
        ctx["current_date"] = datetime.date.today().isoformat()
    try:
        return template.render(**ctx)
    except UndefinedError as exc:
        raise PromptTemplateRenderError(f"template {name!r} referenced undefined variable: {exc}") from exc
    except SecurityError as exc:
        raise PromptTemplateRenderError(f"template {name!r} attempted sandboxed operation: {exc}") from exc
    except jinja2.TemplateNotFound as exc:
        raise PromptTemplateRenderError(f"template {name!r} attempted disallowed include: {exc}") from exc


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
# template - and every template it includes, imports or extends - for how it
# uses what each place a value comes from hands out, and the conversion picks
# the form that answers every use as the reference does, or raises, naming
# the use, when no form does.
#
# The places a value comes from (an *origin*) are the ones the conversion
# sees: a context name (``name:<n>``), an attribute of a Python object by
# name (``attr:<a>``), an item of one (``item``), what iterating one gives
# (``iter``) and what calling one returns (``call``). The reading follows a
# value from its origin through everything that hands it on unchanged - a
# ``set``/``with`` name, a loop variable, ``loop.previtem``, ``|default``,
# ``and``/``or``/``if``-``else``, ``|first`` and the other filters that take
# an item out, ``|sort`` and the others that build a list of the items, a list
# the template builds, a macro's default argument, a template included,
# imported or extended - and records each use against every origin the value
# may have come from. What it cannot follow is *opaque* (neither form is
# known to answer as the reference), and what it cannot read at all - an
# include by a computed name, ``|attr`` or ``attribute=`` by a computed name,
# ``*args`` - makes every origin opaque. The reading over-approximates: a name
# set anywhere stands for every value it is ever set to, an attribute for
# every object it is read on. So it can refuse more than it needs to; a
# value it lets through answers every use the template makes of it as on the
# reference.

import re

NEUTRAL = "neutral"
OBJECT = "object"
VALUE = "value"
OPAQUE = "opaque"

#: Tests that do not read the value.
NEUTRAL_TESTS = frozenset({"defined", "undefined", "none"})

#: Tests whose answer is the same for a member and for its value.
VALUE_TESTS = frozenset({
    "eq", "equalto", "==", "ne", "!=", "lt", "lessthan", "<", "le", "<=", "gt", "greaterthan", ">", "ge",
    ">=", "string", "number", "integer", "float", "boolean", "true", "false", "odd", "even", "divisibleby",
    "lower", "upper", "escaped", "in",
})

#: Attributes an enumeration member has that its value does not.
MEMBER_ATTRIBUTES = frozenset({"value", "name"})

#: Methods of ``str`` whose arguments are formatted (their fields are looked
#: up on the object, and printed with ``str()`` / ``format()``).
FORMAT_METHODS = frozenset({"format", "format_map"})

#: Attributes a member and its value answer alike: the public methods of
#: ``str`` (the engine has them on its strings). Any other attribute of a
#: member - another member, ``int.real``, an attribute of its own - is the
#: object's.
VALUE_ATTRIBUTES = frozenset(n for n in dir(str) if not n.startswith("_")) - FORMAT_METHODS

#: Filters that hand on what they filter (or an item of it) unchanged.
PASSING_FILTERS = frozenset({
    "default", "d", "attr", "first", "last", "random", "min", "max", "sort", "unique", "reverse", "list",
    "select", "reject", "selectattr", "rejectattr", "map", "batch", "slice", "groupby", "dictsort", "items",
})

#: Filters whose result is a text or a number computed from the value.
COMPUTING_FILTERS = frozenset({
    "upper", "lower", "title", "capitalize", "trim", "center", "indent", "truncate", "wordcount", "replace",
    "escape", "e", "forceescape", "urlize", "striptags", "wordwrap", "int", "float", "round", "abs",
    "filesizeformat", "safe", "length", "count",
})

#: How many times the bindings are walked to settle before the reading gives up.
MAX_PASSES = 8

#: Readings each provider keeps (by template and the context names read).
CACHE_LIMIT = 256

_PRINTF = re.compile(r"%(?:\([^)]*\))?[#0 +\-]*(?:\*|\d+)?(?:\.(?:\*|\d+))?[hlL]?(.)")


def _printf_kind(text: str) -> str:
    """How ``text % args`` uses its arguments: ``%r``/``%a`` print the
    object's repr, ``%s`` its ``str()``, the numeric conversions its value."""
    kinds = set()
    for conversion in _PRINTF.findall(text):
        if conversion in "ra":
            kinds.add(OBJECT)
        elif conversion == "s":
            kinds.add(NEUTRAL)
        elif conversion != "%":
            kinds.add(VALUE)
    if OBJECT in kinds and VALUE in kinds:
        return OPAQUE
    if OBJECT in kinds:
        return OBJECT
    if VALUE in kinds:
        return VALUE
    return NEUTRAL


def _attr_kind(attr: str) -> str:
    """The use of a value whose attribute ``attr`` is read."""
    if attr in VALUE_ATTRIBUTES:
        return NEUTRAL
    return OBJECT


_EMPTY: tuple[frozenset[str], frozenset[str]] = (frozenset(), frozenset())

#: The origins of a lookup whose name the reading cannot see: every
#: attribute (``attr:*``) and every item.
ANY_LOOKUP = frozenset({"attr:*", "item"})


class _Reading:
    """One reading of a template and what it includes."""

    def __init__(self, env: Any, names: list[str]) -> None:
        self.env = env
        self.names = frozenset(names)
        #: name -> (origins of its value, origins of its items), over every binding.
        self.bindings: dict[str, tuple[frozenset[str], frozenset[str]]] = {}
        #: The same for loop variables: inside its loop a variable is its
        #: loop's, in a template the loop includes it is any loop's.
        self.loop_bindings: dict[str, tuple[frozenset[str], frozenset[str]]] = {}
        #: Origins of the items of every loop (``loop.previtem``).
        self.loop_items: frozenset[str] = frozenset()
        self.changed = False
        #: (file label, parsed template), in the order they were met.
        self.files: list[tuple[str, Any]] = []
        self.seen: set[str] = set()
        #: Files Jinja2 cannot parse, by name.
        self.broken: set[str] = set()
        self.uptodate: list[Any] = []
        self.found: dict[str, list[Any]] = {}
        self.refused: str | None = None
        #: The first `~` of the templates read (the engine joins a float with
        #: its own text, not Python's `str()`).
        self.concat: str | None = None

    # -- recording ---------------------------------------------------------

    def record(self, origins: frozenset[str], kind: str | None, what: str, node: Any, where: str) -> None:
        if kind is None or not origins:
            return
        text = f"{what} on line {node.lineno}" + (f" of {where!r}" if where else "")
        for origin in origins:
            entry = self.found.setdefault(origin, [None, None])
            if kind in (OBJECT, OPAQUE) and entry[0] is None:
                entry[0] = text
            if kind in (VALUE, OPAQUE) and entry[1] is None:
                entry[1] = text

    def use(self, flow: tuple[frozenset[str], frozenset[str]], kind: str | None, items: str | None,
            what: str, node: Any, where: str) -> None:
        """Record a use of an expression's value (``kind``) and of its items (``items``)."""
        value, inner = flow
        self.record(value, kind, what, node, where)
        self.record(inner, items, what + " (an item of it)", node, where)

    def refuse(self, why: str, node: Any, where: str) -> None:
        if self.refused is None:
            self.refused = f"{why} on line {node.lineno}" + (f" of {where!r}" if where else "")

    def bind(self, name: str, flow: tuple[frozenset[str], frozenset[str]], loop: bool = False) -> None:
        table = self.loop_bindings if loop else self.bindings
        old = table.get(name, _EMPTY)
        new = (old[0] | flow[0], old[1] | flow[1])
        if new != old:
            table[name] = new
            self.changed = True

    # -- templates ---------------------------------------------------------

    def add_file(self, label: str, source: str) -> bool:
        from jinja2 import TemplateSyntaxError

        try:
            tree = self.env.parse(source)
        except TemplateSyntaxError:
            return False
        self.files.append((label, tree))
        return True

    def follow(self, node: Any, where: str) -> None:
        """A template ``node`` includes, imports or extends: read it too."""
        from jinja2 import TemplateNotFound, nodes

        target = node.template
        if isinstance(target, nodes.Const) and isinstance(target.value, str):
            names = [target.value]
        elif isinstance(target, (nodes.List, nodes.Tuple)) and all(
                isinstance(item, nodes.Const) and isinstance(item.value, str) for item in target.items):
            names = [item.value for item in target.items]
        else:
            self.refuse("a template included by a computed name", node, where)
            return
        for name in names:
            if name in self.broken:
                self.refuse(f"{name!r}, which Jinja2 cannot parse,", node, where)
            if name in self.seen:
                continue
            self.seen.add(name)
            try:
                text, _, uptodate = self.env.loader.get_source(self.env, name)
            except TemplateNotFound:
                # The render reports it (or `ignore missing` skips it).
                continue
            if uptodate is not None:
                self.uptodate.append(uptodate)
            if not self.add_file(name, text):
                self.broken.add(name)
                self.refuse(f"{name!r}, which Jinja2 cannot parse,", node, where)

    def run(self) -> None:
        for _ in range(MAX_PASSES):
            self.changed = False
            self.found = {}
            self.refused = None
            self.concat = None
            index = 0
            while index < len(self.files):
                where, tree = self.files[index]
                self.stmts(tree.body, {}, where)
                index += 1
            if not self.changed:
                return
        self.refused = "the template's names did not settle"

    # -- statements --------------------------------------------------------

    def stmts(self, body: list[Any], shadow: dict[str, Any], where: str) -> None:
        for node in body:
            self.stmt(node, shadow, where)

    def target_names(self, target: Any) -> list[str]:
        from jinja2 import nodes

        if isinstance(target, nodes.Name):
            return [target.name]
        if isinstance(target, nodes.Tuple):
            return [name for item in target.items for name in self.target_names(item)]
        return []

    def assign(self, target: Any, flow: tuple[frozenset[str], frozenset[str]], node: Any, where: str,
               loop: bool = False) -> None:
        from jinja2 import nodes

        if isinstance(target, nodes.Name):
            self.bind(target.name, flow, loop)
        elif isinstance(target, nodes.Tuple):
            # Unpacking takes the items out.
            items = (flow[1] | {"iter"}, frozenset())
            for item in target.items:
                self.assign(item, items, node, where, loop)
        else:
            self.use(flow, OPAQUE, OPAQUE, "assigned to a namespace attribute", node, where)

    def stmt(self, node: Any, shadow: dict[str, Any], where: str) -> None:
        from jinja2 import nodes

        if isinstance(node, nodes.Output):
            for child in node.nodes:
                if not isinstance(child, nodes.TemplateData):
                    self.use(self.expr(child, shadow, where), NEUTRAL, OBJECT, "printed", child, where)
        elif isinstance(node, nodes.If):
            self.use(self.expr(node.test, shadow, where), NEUTRAL, None, "tested for truth", node, where)
            self.stmts(node.body, shadow, where)
            for elif_ in node.elif_:
                self.stmt(elif_, shadow, where)
            self.stmts(node.else_, shadow, where)
        elif isinstance(node, nodes.For):
            flow = self.expr(node.iter, shadow, where)
            # Iterating a member gives what iterating its value gives (or
            # fails on both, for a number); a subclass that is not its value
            # iterates as the Python object.
            self.use(flow, NEUTRAL, None, "iterated by a for loop", node, where)
            items = (flow[1] | {"iter"}, frozenset())
            if not items[0] <= self.loop_items:
                self.loop_items = self.loop_items | items[0]
                self.changed = True
            self.assign(node.target, items, node, where, loop=True)
            inner = dict(shadow, loop=None)
            for name in self.target_names(node.target):
                inner[name] = self.loop_bindings.get(name, _EMPTY)
            if node.test is not None:
                self.use(self.expr(node.test, inner, where), NEUTRAL, None, "tested by a loop filter", node, where)
            self.stmts(node.body, inner, where)
            self.stmts(node.else_, shadow, where)
        elif isinstance(node, (nodes.Macro, nodes.CallBlock)):
            params = [arg.name for arg in node.args]
            defaults = node.defaults
            for name, default in zip(params[len(params) - len(defaults):], defaults):
                self.bind(name, self.expr(default, shadow, where))
            if isinstance(node, nodes.CallBlock):
                self.use(self.expr(node.call, shadow, where), NEUTRAL, None, "called", node, where)
            inner = dict(shadow)
            for name in [*params, "varargs", "kwargs", "caller"]:
                inner[name] = None
            self.stmts(node.body, inner, where)
        elif isinstance(node, nodes.FilterBlock):
            self.stmts(node.body, shadow, where)
            self.filter(node.filter, shadow, where)
        elif isinstance(node, nodes.With):
            for target, value in zip(node.targets, node.values):
                self.assign(target, self.expr(value, shadow, where), node, where)
            inner = dict(shadow)
            for target in node.targets:
                for name in self.target_names(target):
                    inner[name] = None
            self.stmts(node.body, inner, where)
        elif isinstance(node, nodes.Assign):
            self.assign(node.target, self.expr(node.node, shadow, where), node, where)
        elif isinstance(node, nodes.AssignBlock):
            self.stmts(node.body, shadow, where)
            if node.filter is not None:
                self.filter(node.filter, shadow, where)
        elif isinstance(node, (nodes.Include, nodes.Import, nodes.FromImport, nodes.Extends)):
            # Natively an import sees the render's context with or without
            # `with context`, so both are read alike.
            self.follow(node, where)
        elif isinstance(node, (nodes.Block, nodes.Scope, nodes.ScopedEvalContextModifier)):
            self.stmts(node.body, shadow, where)
        elif isinstance(node, nodes.OverlayScope):
            self.use(self.expr(node.context, shadow, where), OPAQUE, OPAQUE, "an overlay scope", node, where)
            self.stmts(node.body, shadow, where)
        elif isinstance(node, (nodes.Continue, nodes.Break, nodes.EvalContextModifier, nodes.Template)):
            if isinstance(node, nodes.Template):
                self.stmts(node.body, shadow, where)
        else:
            for child in node.iter_child_nodes():
                if isinstance(child, nodes.Expr):
                    self.use(self.expr(child, shadow, where), OPAQUE, OPAQUE,
                             f"used by a {type(node).__name__} statement", node, where)
                else:
                    self.stmt(child, shadow, where)

    # -- expressions -------------------------------------------------------

    def expr(self, node: Any, shadow: dict[str, Any], where: str) -> tuple[frozenset[str], frozenset[str]]:
        """Record the uses inside ``node``; the origins of its value and of its items."""
        from jinja2 import nodes

        if node is None or isinstance(node, (nodes.Const, nodes.TemplateData)):
            return _EMPTY
        if isinstance(node, nodes.Name):
            value: set[str] = set()
            items: set[str] = set()
            if node.name in shadow:
                local = shadow[node.name]
                if local is not None:
                    value |= local[0]
                    items |= local[1]
            else:
                if node.name in self.names:
                    value.add(f"name:{node.name}")
                if where:
                    looped = self.loop_bindings.get(node.name)
                    if looped is not None:
                        value |= looped[0]
                        items |= looped[1]
            bound = self.bindings.get(node.name)
            if bound is not None:
                value |= bound[0]
                items |= bound[1]
            return frozenset(value), frozenset(items)
        if isinstance(node, (nodes.List, nodes.Tuple)):
            items = set()
            for item in node.items:
                flow = self.expr(item, shadow, where)
                items |= flow[0]
                self.use((frozenset(), flow[1]), None, OPAQUE, "put in a list the template builds", item, where)
            return frozenset(), frozenset(items)
        if isinstance(node, nodes.Dict):
            for pair in node.items:
                self.use(self.expr(pair.key, shadow, where), VALUE, OPAQUE, "a key of a dict the template builds",
                         pair, where)
                self.use(self.expr(pair.value, shadow, where), OPAQUE, OPAQUE, "put in a dict the template builds",
                         pair, where)
            return _EMPTY
        if isinstance(node, nodes.Getattr):
            if isinstance(node.node, nodes.Name) and node.node.name == "loop" and node.attr in (
                    "previtem", "nextitem"):
                return self.loop_items | {f"attr:{node.attr}"}, frozenset()
            flow = self.expr(node.node, shadow, where)
            self.use(flow, _attr_kind(node.attr), OPAQUE, f"read as .{node.attr}", node, where)
            return frozenset({f"attr:{node.attr}"}), frozenset()
        if isinstance(node, nodes.Getitem):
            flow = self.expr(node.node, shadow, where)
            self.use(flow, NEUTRAL, None, "indexed", node, where)
            self.use(self.expr(node.arg, shadow, where), VALUE, OPAQUE, "used as an index", node, where)
            return frozenset({"item"}) | flow[1], frozenset()
        if isinstance(node, nodes.Slice):
            for part in (node.start, node.stop, node.step):
                self.use(self.expr(part, shadow, where), VALUE, OPAQUE, "used in a slice", node, where)
            return _EMPTY
        if isinstance(node, nodes.Call):
            return self.call(node, shadow, where)
        if isinstance(node, nodes.Filter):
            return self.filter(node, shadow, where)
        if isinstance(node, nodes.Test):
            return self.test(node, shadow, where)
        if isinstance(node, nodes.Compare):
            operands = [node.expr] + [op.expr for op in node.ops]
            for operand in operands:
                self.use(self.expr(operand, shadow, where), VALUE, VALUE, "used by a comparison", node, where)
            return _EMPTY
        if isinstance(node, nodes.Concat):
            if self.concat is None:
                self.concat = f"~ on line {node.lineno}" + (f" of {where!r}" if where else "")
            for child in node.nodes:
                self.use(self.expr(child, shadow, where), NEUTRAL, OBJECT, "joined with ~", node, where)
            return _EMPTY
        if isinstance(node, nodes.CondExpr):
            self.use(self.expr(node.test, shadow, where), NEUTRAL, None, "tested for truth", node, where)
            one = self.expr(node.expr1, shadow, where)
            two = self.expr(node.expr2, shadow, where)
            return one[0] | two[0], one[1] | two[1]
        if isinstance(node, (nodes.And, nodes.Or)):
            left = self.expr(node.left, shadow, where)
            right = self.expr(node.right, shadow, where)
            self.use(left, NEUTRAL, None, "tested for truth", node, where)
            return left[0] | right[0], left[1] | right[1]
        if isinstance(node, nodes.Not):
            self.use(self.expr(node.node, shadow, where), NEUTRAL, None, "tested for truth", node, where)
            return _EMPTY
        if isinstance(node, nodes.Mod) and isinstance(node.left, nodes.Const) and isinstance(node.left.value, str):
            kind = _printf_kind(node.left.value)
            self.use(self.expr(node.right, shadow, where), kind, kind, "formatted with %", node, where)
            return _EMPTY
        if isinstance(node, (nodes.BinExpr, nodes.UnaryExpr)):
            for child in node.iter_child_nodes():
                self.use(self.expr(child, shadow, where), VALUE, OPAQUE, "used by an operator", node, where)
            return _EMPTY
        if isinstance(node, (nodes.ContextReference, nodes.DerivedContextReference, nodes.EnvironmentAttribute,
                             nodes.ExtensionAttribute, nodes.ImportedName, nodes.InternalName)):
            return _EMPTY
        for child in node.iter_child_nodes():
            if isinstance(child, nodes.Expr):
                self.use(self.expr(child, shadow, where), OPAQUE, OPAQUE,
                         f"used by {type(node).__name__}", node, where)
        return _EMPTY

    def args(self, node: Any, kind: str, items: str, what: str, shadow: dict[str, Any], where: str) -> None:
        """Every argument of a call, a filter or a test, used as ``kind``."""
        for arg in node.args:
            self.use(self.expr(arg, shadow, where), kind, items, what, node, where)
        for keyword in node.kwargs:
            self.use(self.expr(keyword.value, shadow, where), kind, items, what, node, where)
        for dyn in (node.dyn_args, node.dyn_kwargs):
            if dyn is not None:
                self.use(self.expr(dyn, shadow, where), OPAQUE, OPAQUE, what, node, where)
                self.refuse("arguments passed with * or **", node, where)

    def call(self, node: Any, shadow: dict[str, Any], where: str) -> tuple[frozenset[str], frozenset[str]]:
        from jinja2 import nodes

        callee = node.node
        if isinstance(callee, nodes.Getattr) and callee.attr in FORMAT_METHODS:
            self.use(self.expr(callee.node, shadow, where), OBJECT, OPAQUE, f"read as .{callee.attr}", callee, where)
            if isinstance(callee.node, nodes.Const) and isinstance(callee.node.value, str):
                self.format_fields(callee.node.value, node, where)
            else:
                # Its fields may read any attribute or item of the arguments.
                self.record(ANY_LOOKUP, OPAQUE, f"looked up by str.{callee.attr} of a computed string", node, where)
            self.args(node, OBJECT, OBJECT, f"formatted by str.{callee.attr}", shadow, where)
        else:
            self.use(self.expr(callee, shadow, where), NEUTRAL, None, "called", node, where)
            self.args(node, OPAQUE, OPAQUE, "passed to a call", shadow, where)
        return frozenset({"call"}), frozenset()

    def format_fields(self, text: str, node: Any, where: str) -> None:
        """The lookups of the replacement fields of a literal ``str.format`` string, as uses."""
        import _string
        import string

        try:
            fields = [(name, conversion) for _, name, _, conversion in string.Formatter().parse(text)
                      if name is not None]
            chains = [(list(_string.formatter_field_name_split(name)[1]), conversion)
                      for name, conversion in fields]
        except ValueError:
            return
        for parts, conversion in chains:
            for index, (is_attr, key) in enumerate(parts):
                origin = frozenset({f"attr:{key}" if is_attr else "item"})
                following = parts[index + 1] if index + 1 < len(parts) else None
                if following is not None and following[0]:
                    kind = _attr_kind(following[1])
                    what = f"read as .{following[1]} in a str.format field"
                elif following is not None:
                    kind, what = NEUTRAL, "looked up in a str.format field"
                elif conversion in ("r", "a"):
                    kind, what = OBJECT, f"printed with !{conversion} in a str.format field"
                else:
                    kind, what = NEUTRAL, "printed in a str.format field"
                self.record(origin, kind, what, node, where)

    def test(self, node: Any, shadow: dict[str, Any], where: str) -> tuple[frozenset[str], frozenset[str]]:
        flow = self.expr(node.node, shadow, where)
        if node.name in NEUTRAL_TESTS:
            self.use(flow, NEUTRAL, None, f"tested with 'is {node.name}'", node, where)
        elif node.name in VALUE_TESTS:
            self.use(flow, VALUE, VALUE, f"tested with 'is {node.name}'", node, where)
        else:
            self.use(flow, OPAQUE, OPAQUE, f"tested with 'is {node.name}'", node, where)
        self.args(node, VALUE, VALUE if node.name == "in" else OPAQUE, f"an argument of test '{node.name}'",
                  shadow, where)
        return _EMPTY

    def keyword(self, node: Any, name: str, position: int | None) -> Any:
        """The argument ``name`` of a filter or test node (by keyword or ``position``)."""
        for keyword in node.kwargs:
            if keyword.key == name:
                return keyword.value
        if position is not None and position < len(node.args):
            return node.args[position]
        return None

    def attribute(self, origins: frozenset[str], path: Any, then: str | None, node: Any,
                  where: str) -> frozenset[str]:
        """Items at ``origins`` read through an ``attribute=`` path; the origins it ends at."""
        from jinja2 import nodes

        if not isinstance(path, nodes.Const) or not isinstance(path.value, (str, int)):
            self.record(origins, OPAQUE, f"read through a computed attribute by filter '{node.name}'", node, where)
            self.record(ANY_LOOKUP, OPAQUE, f"read through a computed attribute by filter '{node.name}'", node,
                        where)
            return frozenset()
        parts = [path.value] if isinstance(path.value, int) else path.value.split(".")
        for part in parts:
            if isinstance(part, int) or part.isdigit():
                self.record(origins, NEUTRAL, f"indexed by filter '{node.name}'", node, where)
                origins = frozenset({"item"})
            else:
                self.record(origins, _attr_kind(part), f"read as .{part} by filter '{node.name}'", node, where)
                origins = frozenset({f"attr:{part}"})
        self.record(origins, then, f"used by filter '{node.name}'", node, where)
        return origins

    def filter(self, node: Any, shadow: dict[str, Any], where: str) -> tuple[frozenset[str], frozenset[str]]:
        from jinja2 import nodes

        name = node.name
        what = f"filtered with '{name}'"
        source = self.expr(node.node, shadow, where)
        items = source[1] | {"iter"}
        if name in ("default", "d"):
            self.use(source, NEUTRAL, None, what, node, where)
            fallback = self.keyword(node, "default_value", 0)
            other = self.expr(fallback, shadow, where)
            boolean = self.keyword(node, "boolean", 1)
            self.use(self.expr(boolean, shadow, where), NEUTRAL, None, what, node, where)
            return source[0] | other[0], source[1] | other[1]
        if name == "string":
            self.use(source, NEUTRAL, OBJECT, what, node, where)
            return _EMPTY
        if name == "pprint":
            self.use(source, OBJECT, OBJECT, what, node, where)
            self.args(node, VALUE, OPAQUE, what, shadow, where)
            return _EMPTY
        if name == "attr":
            attr = self.keyword(node, "name", 0)
            if isinstance(attr, nodes.Const) and isinstance(attr.value, str):
                self.use(source, _attr_kind(attr.value), OPAQUE, f"read as .{attr.value} by filter 'attr'", node, where)
                return frozenset({f"attr:{attr.value}"}), frozenset()
            self.use(source, OPAQUE, OPAQUE, what, node, where)
            self.args(node, VALUE, OPAQUE, what, shadow, where)
            self.record(ANY_LOOKUP, OPAQUE, "read by filter 'attr' with a computed name", node, where)
            return _EMPTY
        if name == "format":
            self.use(source, VALUE, OPAQUE, what, node, where)
            if isinstance(node.node, nodes.Const) and isinstance(node.node.value, str):
                kind = _printf_kind(node.node.value)
                self.args(node, kind, kind, "formatted by filter 'format'", shadow, where)
            else:
                self.args(node, OPAQUE, OPAQUE, "formatted by filter 'format'", shadow, where)
            return _EMPTY
        if node.dyn_args is not None or node.dyn_kwargs is not None:
            self.use(source, OPAQUE, OPAQUE, what, node, where)
            self.args(node, OPAQUE, OPAQUE, what, shadow, where)
            return _EMPTY
        if name in ("first", "last", "random"):
            self.use(source, VALUE, None, what, node, where)
            self.args(node, VALUE, OPAQUE, what, shadow, where)
            return frozenset(items), frozenset()
        if name in ("min", "max", "sort", "unique", "sum"):
            position = {"sort": 2, "unique": 1, "min": 1, "max": 1, "sum": 0}[name]
            path = self.keyword(node, "attribute", position)
            self.use(source, VALUE, None, what, node, where)
            if path is None:
                self.record(frozenset(items), VALUE, f"compared by filter '{name}'", node, where)
            else:
                self.attribute(frozenset(items), path, VALUE, node, where)
            for index, arg in enumerate(node.args):
                if arg is not path:
                    self.use(self.expr(arg, shadow, where), VALUE, OPAQUE, what, node, where)
            for keyword in node.kwargs:
                if keyword.value is not path:
                    self.use(self.expr(keyword.value, shadow, where), VALUE, OPAQUE, what, node, where)
            if name in ("min", "max"):
                return frozenset(items), frozenset()
            if name == "sum":
                return _EMPTY
            return frozenset(), frozenset(items)
        if name in ("reverse", "list"):
            self.use(source, VALUE, None, what, node, where)
            return frozenset(), frozenset(items)
        if name in ("select", "reject"):
            self.use(source, VALUE, None, what, node, where)
            self.select(frozenset(items), node, 0, shadow, where)
            return frozenset(), frozenset(items)
        if name in ("selectattr", "rejectattr"):
            self.use(source, VALUE, None, what, node, where)
            path = node.args[0] if node.args else None
            if path is None:
                self.refuse(f"filter '{name}' without an attribute", node, where)
                return _EMPTY
            # The test reads the attribute; `select` below records its use there.
            ends = self.attribute(frozenset(items), path, None, node, where)
            self.select(ends, node, 1, shadow, where)
            return frozenset(), frozenset(items)
        if name == "map":
            self.use(source, VALUE, None, what, node, where)
            path = self.keyword(node, "attribute", None)
            if path is not None:
                ends = self.attribute(frozenset(items), path, None, node, where)
                fallback = self.expr(self.keyword(node, "default", None), shadow, where)
                return frozenset(), ends | fallback[0]
            first = node.args[0] if node.args else None
            if isinstance(first, nodes.Const) and isinstance(first.value, str):
                applied = first.value
                kind = (NEUTRAL if applied == "string" else OBJECT if applied == "pprint"
                        else OPAQUE if applied in PASSING_FILTERS else VALUE)
                self.record(frozenset(items), kind, f"mapped with filter '{applied}'", node, where)
                for arg in node.args[1:]:
                    self.use(self.expr(arg, shadow, where), VALUE, OPAQUE, what, node, where)
                for keyword in node.kwargs:
                    self.use(self.expr(keyword.value, shadow, where), VALUE, OPAQUE, what, node, where)
                return _EMPTY
            self.record(frozenset(items), OPAQUE, what, node, where)
            self.args(node, OPAQUE, OPAQUE, what, shadow, where)
            self.refuse("filter 'map' with a computed filter", node, where)
            return _EMPTY
        if name == "join":
            self.use(source, VALUE, None, what, node, where)
            separator = self.keyword(node, "d", 0)
            self.use(self.expr(separator, shadow, where), VALUE, OPAQUE, what, node, where)
            path = self.keyword(node, "attribute", 1)
            if path is None:
                self.record(frozenset(items), NEUTRAL, "joined by filter 'join'", node, where)
            else:
                self.attribute(frozenset(items), path, NEUTRAL, node, where)
            return _EMPTY
        if name == "groupby":
            self.use(source, VALUE, None, what, node, where)
            path = self.keyword(node, "attribute", 0)
            self.record(frozenset(items), OPAQUE, "grouped by filter 'groupby'", node, where)
            if path is not None:
                self.record(self.attribute(frozenset(items), path, VALUE, node, where), OPAQUE,
                            "grouped by filter 'groupby'", node, where)
            for arg in node.args[1:]:
                self.use(self.expr(arg, shadow, where), VALUE, OPAQUE, what, node, where)
            for keyword in node.kwargs:
                if keyword.value is not path:
                    self.use(self.expr(keyword.value, shadow, where), OPAQUE, OPAQUE, what, node, where)
            return _EMPTY
        if name in ("length", "count"):
            self.use(source, VALUE, None, what, node, where)
            return _EMPTY
        if name in COMPUTING_FILTERS:
            self.use(source, VALUE, OPAQUE, what, node, where)
            self.args(node, VALUE, OPAQUE, what, shadow, where)
            return _EMPTY
        if name == "tojson":
            self.use(source, VALUE, VALUE, what, node, where)
            self.record(frozenset({"iter", "item"}), VALUE, what, node, where)
            self.args(node, VALUE, OPAQUE, what, shadow, where)
            return _EMPTY
        # `batch`, `slice`, `dictsort`, `items`, `xmlattr`, `urlencode` and
        # the rest: what they hand on, or how they read it, is not followed.
        self.use(source, OPAQUE, OPAQUE, what, node, where)
        self.record(frozenset({"iter", "item"}), OPAQUE, what, node, where)
        self.args(node, OPAQUE, OPAQUE, what, shadow, where)
        return _EMPTY

    def select(self, origins: frozenset[str], node: Any, position: int, shadow: dict[str, Any],
               where: str) -> None:
        """``select``-like filters: the test named at ``position`` applied to ``origins``."""
        from jinja2 import nodes

        test = node.args[position] if position < len(node.args) else None
        if test is None:
            self.record(origins, NEUTRAL, f"tested for truth by filter '{node.name}'", node, where)
        elif isinstance(test, nodes.Const) and isinstance(test.value, str):
            kind = NEUTRAL if test.value in NEUTRAL_TESTS else VALUE if test.value in VALUE_TESTS else OPAQUE
            self.record(origins, kind, f"tested with 'is {test.value}' by filter '{node.name}'", node, where)
        else:
            self.record(origins, OPAQUE, f"tested by filter '{node.name}'", node, where)
            self.refuse(f"filter '{node.name}' with a computed test", node, where)
        for arg in node.args[position + 1:]:
            self.use(self.expr(arg, shadow, where), VALUE, VALUE, f"an argument of filter '{node.name}'", node, where)
        for keyword in node.kwargs:
            self.use(self.expr(keyword.value, shadow, where), OPAQUE, OPAQUE, f"an argument of filter '{node.name}'",
                     node, where)

    # -- the answer --------------------------------------------------------

    def summary(self) -> dict[str, Any]:
        """``{origin: (first object use, first value use)}`` and the reason every origin is opaque, if any."""
        return {"uses": {origin: tuple(entry) for origin, entry in self.found.items()}, "refused": self.refused,
                "concat": self.concat}


def context_uses(env: Any, source: str, names: list[str], label: str = "") -> tuple[dict[str, Any], list[Any]]:
    """How ``source`` (and what it includes, imports or extends) uses what may be such a value.

    ``names``: the context names that hold one; ``label``: the template's file
    name, for messages. The answer is ``(summary, uptodate)``: the summary
    maps each origin (``name:<n>``, ``attr:<a>``, ``item``, ``iter``,
    ``call``) a use was recorded for to ``(object, value)`` - the first use
    that needs the Python object and the first that needs the value, each
    ``None`` or its description - gives under ``refused`` why every
    origin is opaque (``None`` when none is) and under ``concat`` the first
    ``~`` the templates have (``None`` when they have none); ``uptodate`` holds the loader's
    up-to-date checks of the files read, for the caller to cache the answer
    by.
    """
    reading = _Reading(env, names)
    if not reading.add_file("", source):
        return {"uses": {}, "refused": "the template cannot be parsed by Jinja2", "concat": None}, []
    if label:
        reading.seen.add(label)
    reading.run()
    return reading.summary(), reading.uptodate
