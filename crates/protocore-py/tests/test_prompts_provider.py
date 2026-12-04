# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The native prompt provider against Jinja2, through the Python surface.

Three things are checked here that the crate's own golden test cannot see:

* the golden cases replayed through ``JinjaPromptTemplateProvider.render``,
  so the conversion of Python contexts and the exceptions raised are the
  binding's;
* contexts holding Python objects that are not plain data (instances,
  properties, ``OrderedDict``, enums, ``Path``, subclasses of builtins,
  objects that raise), rendered side by side with the reference's
  ``SandboxedEnvironment`` configuration, which this file restates;
* the module surface: the registry, the template directory, the loader,
  ``bundled_prompt_provider`` and its ``_BUNDLED`` cache.
"""
from __future__ import annotations

import collections
import dataclasses
import datetime
import enum
import json
import os
import time
from pathlib import Path

import jinja2
import pytest
from jinja2.exceptions import SecurityError, TemplateSyntaxError, UndefinedError
from jinja2.sandbox import SandboxedEnvironment

import protocore.prompts as prompts_pkg
from protocore.contracts.prompts import (
    IPromptTemplateProvider,
    PromptTemplateNotFoundError,
    PromptTemplateRenderError,
)
from protocore.prompts import BUNDLED_TEMPLATE_DIR, BUNDLED_TEMPLATES, JinjaPromptTemplateProvider
from protocore.prompts import bundled_prompt_provider
from protocore.prompts import jinja_provider

def _golden() -> Path:
    """The golden file answered on this interpreter: ``prompts.jsonl`` on the
    reference's (``reference_env.toml``), ``prompts-py3<minor>.jsonl`` (the
    synthetic corpus) on a version of its matrix."""
    import sys
    import tomllib

    root = Path(__file__).resolve().parents[3] / "export" / "gate"
    reference = tomllib.loads((root / "reference_env.toml").read_text(encoding="utf-8"))["python"]
    minor = sys.version_info.minor
    if int(reference.split(".")[1]) == minor:
        return root / "golden" / "prompts.jsonl"
    return root / "golden" / f"prompts-py3{minor}.jsonl"


GOLDEN = _golden()

#: The cases the crate's golden test lists as known differences.
KNOWN_DIFFERENCES = {
    "val_concat", "val_concat_float", "f_string", "t_callable",
    "c_macro_varargs", "c_loop_controls", "e_type_add", "e_unpack", "i_bad_included",
}


def _decode(value):
    if isinstance(value, list):
        return [_decode(v) for v in value]
    if isinstance(value, dict):
        if set(value) == {"$tuple"}:
            return tuple(_decode(v) for v in value["$tuple"])
        if set(value) == {"$dict"}:
            return {_decode(k): _decode(v) for k, v in value["$dict"]}
        if set(value) == {"$float"}:
            return float(value["$float"])
        if set(value) == {"$int"}:
            return int(value["$int"])
        return {k: _decode(v) for k, v in value.items()}
    return value


def _class_name(exc: BaseException) -> str:
    cls = type(exc)
    return cls.__qualname__ if cls.__module__ == "builtins" else f"{cls.__module__}.{cls.__qualname__}"


def _outcome(call):
    try:
        return {"ok": call()}
    except Exception as exc:  # noqa: BLE001 - the class is the result
        return {"error": _class_name(exc), "message": str(exc)}


def _cases():
    return [json.loads(line) for line in GOLDEN.read_text(encoding="utf-8").splitlines()]


def _write(tmp: Path, files: dict[str, str]) -> Path:
    for name, body in files.items():
        path = tmp / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body.encode("utf-8"))
    return tmp


@pytest.mark.parametrize("case", _cases(), ids=lambda c: c["id"])
def test_golden_case_through_python(case, tmp_path):
    kwargs = {"inject_current_date": False}
    if case["files"] is not None:
        kwargs["template_dir"] = _write(tmp_path, case["files"])
    if case["registry"] is not None:
        kwargs["registry"] = case["registry"]
    if case["include_allowlist"] is not None:
        kwargs["include_allowlist"] = frozenset(case["include_allowlist"])
    provider = JinjaPromptTemplateProvider(**kwargs)
    got = _outcome(lambda: provider.render(case["name"], _decode(case["context"])))
    if "message" in got and "template_dir" in kwargs:
        # The search path is quoted as its repr: a Windows path appears there with its backslashes doubled.
        shown = str(kwargs["template_dir"])
        got["message"] = got["message"].replace(repr(shown)[1:-1], "<template_dir>").replace(shown, "<template_dir>")
    if case["id"] in KNOWN_DIFFERENCES:
        assert got != case["expect"], "listed as a known difference but agrees now"
    else:
        assert got == case["expect"]


# --------------------------------------------------------------------------
# Python objects in the context, side by side with Jinja2
# --------------------------------------------------------------------------


class _Reference:
    """The reference provider's configuration and error wrapping, restated."""

    def __init__(self, template_dir: Path, registry: dict[str, str], include_allowlist=None):
        self._registry = registry
        self._env = SandboxedEnvironment(
            loader=jinja2.FileSystemLoader(str(template_dir)),
            undefined=jinja2.StrictUndefined,
            autoescape=False,
            keep_trailing_newline=False,
            trim_blocks=True,
            lstrip_blocks=True,
        )

    def render(self, name, context=None):
        file_name = self._registry[name]
        try:
            template = self._env.get_template(file_name)
        except TemplateSyntaxError as exc:
            raise PromptTemplateRenderError(f"template {name!r} ({file_name!r}) failed to parse: {exc}") from exc
        try:
            return template.render(**dict(context or {}))
        except UndefinedError as exc:
            raise PromptTemplateRenderError(f"template {name!r} referenced undefined variable: {exc}") from exc
        except SecurityError as exc:
            raise PromptTemplateRenderError(f"template {name!r} attempted sandboxed operation: {exc}") from exc


class Color(enum.StrEnum):
    RED = "red"


class Level(enum.IntEnum):
    HIGH = 3


@dataclasses.dataclass
class Point:
    x: int
    y: float
    tags: list[str] = dataclasses.field(default_factory=list)


class Thing:
    kind = "thing"

    def __init__(self):
        self.name = "Widget"
        self.count = 2
        self._secret = "hidden"
        self.nested = {"k": [1, 2]}

    @property
    def label(self):
        return f"{self.name}#{self.count}"

    def greet(self, who, punct="!"):
        return f"hi {who}{punct}"

    def __str__(self):
        return f"<Thing {self.name}>"


class Boom:
    def __str__(self):
        raise RuntimeError("str failed")

    @property
    def bad(self):
        raise ValueError("property failed")


class Danger:
    def run(self):
        return "ran"

    run.unsafe_callable = True


class MyList(list):
    pass


#: What a template must never reach through a bound `str.format`.
SECRET = "never-rendered"


class Formats:
    """Bound `str.format` / `format_map` methods behind attributes: the
    sandbox hands out its own formatter in their place."""

    def __init__(self):
        self.fmt = "{0.__class__.__init__.__globals__[SECRET]}".format
        self.fmt_map = "{o.__init__.__globals__[SECRET]}".format_map
        self.plain = "{0}-{1}".format

    def __str__(self):
        return "Formats!"


class Template(enum.StrEnum):
    LEAK = "{0.__init__.__globals__[SECRET]}"
    FAST = "fast"


class MyStr(str):
    pass


class MyInt(int):
    pass


class MyFloat(float):
    pass


class EnumHolder:
    color = Color.RED
    level = Level.HIGH


CONTEXT = {
    "thing": Thing(),
    "point": Point(1, 2.5, ["a"]),
    "od": collections.OrderedDict([("b", 1), ("a", 2)]),
    "color": Color.RED,
    "level": Level.HIGH,
    "path": Path("/tmp/x.txt"),
    "date": datetime.date(2026, 5, 19),
    "fs": frozenset({"only"}),
    "mylist": MyList([3, 1]),
    "mystr": MyStr("sub {0}"),
    "huge": 2**130,
    "boom": Boom(),
    "danger": Danger(),
    "self_ref": None,
    "formats": Formats(),
    "template": Template.LEAK,
    "fast": Template.FAST,
    "gen": (x for x in [1]),
    "colors": [Color.RED],
    "by_color": {Color.RED: Level.HIGH},
    "myint": MyInt(5),
    "myfloat": MyFloat(1.5),
    "holder": EnumHolder(),
}
_loop = [1]
_loop.append(_loop)
CONTEXT["self_ref"] = _loop

OBJECT_TEMPLATES = {
    "attrs": "{{ thing }}|{{ thing.name }}|{{ thing.count + 1 }}|{{ thing.label }}|{{ thing.kind }}|{{ thing.nested.k[1] }}",
    "method": "{{ thing.greet('you') }}|{{ thing.greet('x', punct='?') }}",
    "dataclass": "{{ point }}|{{ point.x }}|{{ point.y }}|{{ point.tags|join(',') }}",
    "ordered": "{{ od }}|{% for k, v in od.items() %}{{ k }}{{ v }}{% endfor %}|{{ od.b }}|{{ od['a'] }}|{{ od|length }}",
    "enums": "{{ color }}|{{ level }}|{{ colors }}|{{ by_color }}|{{ color.upper() }}|{{ color|tojson }}",
    "enum_in_a_template_list": "{{ [color] }}|{{ '{!r}'.format(color) }}",
    "enum_operators": "{{ color == 'red' }}|{{ level + 1 }}|{{ color in ['red'] }}|{{ level < 4 }}|{{ color + '!' }}"
                      "|{{ {'red': 1}[color] }}|{{ level * 'ab' }}|{{ color is string }}|{{ level is number }}",
    "enums_in_containers": "{{ 'red' in colors }}|{{ colors[0] == 'red' }}|{{ colors|join(',') }}|{{ colors|length }}"
                           "|{% for c in colors %}{{ c == 'red' }}{% endfor %}|{{ by_color['red'] }}",
    "scalar_subclasses": "{{ mystr == 'sub {0}' }}|{{ myint + 1 }}|{{ myint < 6 }}|{{ myfloat * 2 }}|{{ myfloat > 1 }}",
    "enum_attribute_through_object": "{{ holder.color == 'red' }}|{{ holder.level > 2 }}",
    "jinja2_globals_defined": "{{ lipsum is defined }}|{{ cycler is defined }}|{{ joiner is defined }}"
                              "|{{ namespace is defined }}|{{ range is defined }}|{{ dict is defined }}",
    "jinja2_global_internals": "{{ cycler.__init__ }}",
    "misc": "{{ path }}|{{ path.name }}|{{ date }}|{{ date.year }}|{{ fs }}|{{ mylist }}|{{ mylist|sort }}|{{ huge }}",
    "truthy": "{% if thing %}t{% endif %}{% if mylist %}l{% endif %}{% if fs %}f{% endif %}",
    "unsafe_private": "{{ thing._secret }}",
    "unsafe_dunder": "{{ thing.__dict__ }}",
    "unsafe_class_chain": "{{ thing.__class__.__mro__ }}",
    "missing_attr": "{{ thing.nope }}",
    "missing_on_dataclass": "{{ point.z }}",
    "str_raises": "{{ boom }}",
    "property_raises": "{{ boom.bad }}",
    "unsafe_callable": "{{ danger.run() }}",
    "str_subclass_format": "{{ mystr.format(1) }}",
    "str_subclass_format_unsafe": "{{ mystr.format(thing) }}|{{ '{0.__class__}'.format(thing) }}",
    "self_reference": "{{ self_ref }}",
    "defined_unsafe": "{{ thing._secret is defined }}",
    "bound_format_attribute": "{{ formats.fmt(formats) }}",
    "bound_format_set": "{% set f = formats.fmt %}{{ f(formats) }}",
    "bound_format_item_fallback": "{{ formats['fmt'](formats) }}",
    "bound_format_attr_filter": "{{ (formats|attr('fmt'))(formats) }}",
    "bound_format_plain": "{{ formats.plain(1, 'x') }}",
    "bound_format_map": "{{ formats.fmt_map({'o': formats}) }}",
    "bound_format_map_arity": "{{ formats.fmt_map({}, {}) }}",
    "bound_format_wrapped_globals": "{{ formats.fmt.__globals__ }}",
    "strenum_format_set": "{% set f = template.format %}{{ f(formats) }}",
    "strenum_format_member": "{{ fast.format() }}",
    "format_chain_through_undefined": "{{ '{0.__class__.__init__.__globals__}'.format(formats) }}",
    "format_repr_of_unsafe": "{{ '{0.__class__!r}'.format(formats) }}",
    "format_map_literal": "{{ '{a}-{b}'.format_map({'a': 1, 'b': 'x'}) }}",
    "unsafe_chain_on_undefined": "{{ thing.greet.__self__.__class__ }}",
    "unsafe_call_through_item": "{{ thing['__init__']() }}",
    "generator_frame": "{{ gen.gi_frame }}",
    "generator_yieldfrom": "{{ gen.gi_yieldfrom }}",
}


#: An object that is a subclass of str, int or float stays a Python object,
#: so its attributes and str() are exact; the engine's operators do not see
#: the number or the text in it. (None of the templates differs.)
KNOWN_OBJECT_DIFFERENCES: set[str] = set()


@pytest.mark.parametrize("name", sorted(OBJECT_TEMPLATES))
def test_python_objects_render_as_jinja2(name, tmp_path):
    _write(tmp_path, {f"{name}.j2": OBJECT_TEMPLATES[name]})
    registry = {name: f"{name}.j2"}
    native = JinjaPromptTemplateProvider(template_dir=tmp_path, registry=registry, inject_current_date=False)
    reference = _Reference(tmp_path, registry)
    want = _outcome(lambda: reference.render(name, CONTEXT))
    got = _outcome(lambda: native.render(name, CONTEXT))
    if name in KNOWN_OBJECT_DIFFERENCES:
        assert got != want, "listed as a known difference but agrees now"
        assert got.get("error") == "TypeError", got
    else:
        assert got == want


class Loud(str):
    def upper(self):
        return "OWN"


class Mixed(str, enum.Enum):
    RED = "red"


@pytest.mark.parametrize(("value", "why"), [(Loud("x"), 'defines "upper"'), (Mixed.RED, "prints otherwise")])
@pytest.mark.parametrize("source", ["{{ v == 'x' }}", "{{ v|length }}", "{{ v|upper }}", "{{ 'r' in v }}",
                                    "{% for c in [v] %}{{ c == 'x' }}{% endfor %}", "{% macro m(a) %}{{ a }}{% endmacro %}{{ m(v) }}",
                                    "{{ h.v == 'x' }}", "{% for c in h.vs %}{{ c == 'x' }}{% endfor %}"])
def test_a_str_subclass_that_is_not_its_value_is_refused_loudly_where_the_template_uses_its_value(
        value, why, source, tmp_path):
    # As a Python object the engine's operators would not see its value; as
    # its value it would print or answer otherwise. Where the template uses
    # it as a value (an operator, a filter, an argument) either form would be
    # a different render without an error, so the native provider refuses it.
    _write(tmp_path, {"t.j2": source})
    native = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"t": "t.j2"}, inject_current_date=False)
    holder = Holder([value], value)
    with pytest.raises(TypeError, match=why):
        native.render("t", {"v": value, "h": holder})


@dataclasses.dataclass
class Holder:
    vs: list
    v: object

    def get_v(self):
        return self.v


#: Where a member of a ``(str, Enum)`` class, a ``StrEnum`` / ``IntEnum``
#: member or a str subclass that is not its value is only printed, tested or
#: read through, the native render is the reference's - in the context, in a
#: container of it, as an attribute or item of an object, in a loop.
PRESENCE_TEMPLATES = {
    "unused": "x",
    "printed": "{{ mixed }}|{{ loud }}|{{ mixeds }}|{{ by_mixed }}",
    "loop": "{% for c in mixeds %}{{ c }};{% endfor %}{{ mixeds|join(',') }}",
    "attribute": "{{ holder.v }}|{% for c in holder.vs %}[{{ c }}]{% endfor %}",
    "item": "{{ mixeds[0] }}|{{ by_mixed['c'] }}|{{ by_mixed.c }}",
    "neutral": "{{ mixed ~ '!' }}|{{ mixed|string }}|{% if mixed %}T{% endif %}|{{ mixed is defined }}",
    "own_attributes": "{{ mixed.value }}|{{ mixed.name }}|{{ holder.v.value }}",
    "str_method": "{{ mixed.upper() }}|{{ color.upper() }}",
    "format": "{{ '{0}'.format(mixed) }}|{{ '{0.value}'.format(mixed) }}|{{ '{0.value}'.format(color) }}"
              "|{{ '{0.v.value}'.format(holder) }}|{{ '{!r}'.format(color) }}",
    "member_attribute_default": "{{ color.value|default('NONE') }}|{{ color.name|default('NONE') }}"
                                "|{{ level.value|default(0) }}",
    "member_attribute_defined": "{{ color.value if color.value is defined else 'ND' }}|{{ color.value is defined }}",
    "member_attribute_through_object": "{{ members.c.value|default('D') }}",
    "member_attribute_in_loop": "{% for m in colors %}{{ m.value|default('D') }}{% endfor %}",
    "member_attribute_through_set": "{% set x = color %}{{ x.value|default('D') }}",
    "member_pprint": "{{ color|pprint }}",
    "member_value": "{{ color == 'red' }}|{{ level > 2 }}|{{ color|upper }}|{{ level + 1 }}",
    "in_a_template_list": "{% for c in [mixed] %}{{ c }}{% endfor %}|{{ [color] }}|{{ [mixed] }}",
    "member_attribute_through_set_of_an_attribute": "{% set x = holder.v %}{{ x.value|default('D') }}",
    "member_attribute_through_include_and_extends": "{% set x = color %}{% include 'inc.j2' %}|{% for m in colors %}"
                                                    "{% include 'inc_m.j2' %}{% endfor %}",
    "member_attribute_through_filters": "{{ (colors|first).value|default('N') }}|{{ colors|map(attribute='name')|join }}"
                                        "|{{ colors|selectattr('value', 'defined')|list|length }}"
                                        "|{{ (color|default('x')).value|default('N') }}|{{ '%r'|format(color) }}"
                                        "|{{ color.RED|default('N') }}|{{ holder.get_v().value|default('N') }}",
    "member_previtem": "{% for m in colors %}{% if loop.previtem is defined %}{{ loop.previtem.value }}{% endif %}"
                       "{% endfor %}",
}

#: Templates included by the presence templates.
PRESENCE_INCLUDES = {"inc.j2": "{{ x.value|default('N') }}", "inc_m.j2": "{{ m.value|default('N') }}"}


@pytest.mark.parametrize("name", sorted(PRESENCE_TEMPLATES))
def test_enum_members_and_str_subclasses_render_as_jinja2_where_present_or_printed(name, tmp_path):
    _write(tmp_path, {f"{name}.j2": PRESENCE_TEMPLATES[name], **PRESENCE_INCLUDES})
    registry = {name: f"{name}.j2"}
    native = JinjaPromptTemplateProvider(template_dir=tmp_path, registry=registry, inject_current_date=False,
                                         include_allowlist=frozenset(PRESENCE_INCLUDES))
    reference = _Reference(tmp_path, registry, frozenset(PRESENCE_INCLUDES))
    context = dict(CONTEXT, mixed=Mixed.RED, loud=Loud("x"), mixeds=[Mixed.RED, Mixed.RED],
                   by_mixed={"c": Mixed.RED}, holder=Holder([Mixed.RED], Mixed.RED),
                   members={"c": CONTEXT["color"]})
    assert _outcome(lambda: native.render(name, context)) == _outcome(lambda: reference.render(name, context))


#: Classes with annotations in the body and nothing else of their own. Up to
#: 3.13 such a class keeps `__annotations__`; from 3.14 on (PEP 649) it keeps
#: the function that evaluates them (`__annotate_func__`), unless the module
#: says `from __future__ import annotations`, as this one does - so they are
#: made by a body compiled without it. Neither changes an instance.
_ANNOTATED: dict = {"enum": enum}
exec(compile("class AnnotatedStr(str):\n    label: str\n\n"
             "class AnnotatedColor(enum.StrEnum):\n    label: str\n    RED = 'red'\n",
             "<annotated>", "exec", dont_inherit=True), _ANNOTATED)
AnnotatedStr, AnnotatedColor = _ANNOTATED["AnnotatedStr"], _ANNOTATED["AnnotatedColor"]


@pytest.mark.parametrize("value", [AnnotatedStr("x"), AnnotatedColor.RED], ids=["str", "enum"])
def test_a_class_with_annotations_in_its_body_renders_as_one_without(value, tmp_path):
    source = "{{ c }}|{{ c == 'x' }}|{{ c|upper }}|{{ c ~ '!' }}|{{ [c]|length }}|{% if c %}t{% endif %}"
    _write(tmp_path, {"t.j2": source})
    native = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"t": "t.j2"}, inject_current_date=False)
    reference = _Reference(tmp_path, {"t": "t.j2"})
    context = {"c": value}
    assert _outcome(lambda: native.render("t", context)) == _outcome(lambda: reference.render("t", context))


@pytest.mark.parametrize("source", [
    "{{ color.value }}{{ color == 'red' }}",
    "{% set x = holder.v %}{{ x.value|default('D') }}{{ x == 'red' }}",
    "{% macro f(v) %}{{ v.value|default('D') }}{% endmacro %}{{ f(color) }}",
    "{{ [color] }}{{ [color] == ['red'] }}",
    "{% set n = 'x.j2' %}{% include n ignore missing %}{{ color }}",
    "{% for i in [1] %}{{ loop.cycle(color).value }}{% endfor %}",
    "{{ colors|batch(1)|list }}",
    "{% set ns = namespace(v=color) %}{{ ns.v.value }}",
])
def test_an_enum_member_neither_form_answers_is_refused_loudly(source, tmp_path):
    # Natively a member is its value (no `.value`) or the Python object (the
    # engine's operators do not see its value): where the template needs
    # both, or hands it where the analysis does not follow, the render is
    # refused rather than answered otherwise.
    _write(tmp_path, {"t.j2": source})
    native = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"t": "t.j2"}, inject_current_date=False)
    with pytest.raises(TypeError, match="enumeration member|cannot render"):
        native.render("t", dict(CONTEXT, holder=Holder([], CONTEXT["color"])))


@pytest.mark.parametrize("source", ["{{ lipsum(2) }}", "{{ cycler('a').next() }}", "{{ joiner() }}", "{{ lipsum }}"])
def test_the_jinja2_globals_the_engine_lacks_fail_loudly(source, tmp_path):
    _write(tmp_path, {"t.j2": source})
    native = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"t": "t.j2"}, inject_current_date=False)
    with pytest.raises(TypeError, match="does not provide"):
        native.render("t", {})


# --------------------------------------------------------------------------
# The module surface
# --------------------------------------------------------------------------


def test_provider_is_the_protocol_and_lists_its_templates():
    provider = JinjaPromptTemplateProvider()
    assert isinstance(provider, IPromptTemplateProvider)
    assert provider.known_templates == tuple(BUNDLED_TEMPLATES)
    assert provider._template_dir == BUNDLED_TEMPLATE_DIR
    assert dict(provider._registry) == dict(BUNDLED_TEMPLATES)
    assert provider._inject_current_date is True
    assert type(JinjaPromptTemplateProvider).__name__ == "type"
    assert JinjaPromptTemplateProvider.__module__ == "protocore.prompts.jinja_provider"


def test_bundled_registry_and_directory():
    assert type(BUNDLED_TEMPLATES).__name__ == "mappingproxy"
    assert BUNDLED_TEMPLATES["leader_system"] == "leader_system.j2"
    assert len(BUNDLED_TEMPLATES) == 20
    assert BUNDLED_TEMPLATE_DIR == Path(prompts_pkg.__file__).parent / "templates"
    assert all((BUNDLED_TEMPLATE_DIR / f).is_file() for f in BUNDLED_TEMPLATES.values())
    assert jinja_provider._BUNDLED_INCLUDE_ALLOWLIST == frozenset({"macros.j2", "environment_manifest.j2"})


def test_bundled_prompt_provider_caches_in_the_package(monkeypatch):
    monkeypatch.setattr(prompts_pkg, "_BUNDLED", None)
    first = bundled_prompt_provider()
    assert prompts_pkg._BUNDLED is first
    assert bundled_prompt_provider() is first
    monkeypatch.setattr(prompts_pkg, "_BUNDLED", None)
    assert bundled_prompt_provider() is not first


def test_registry_and_allowlist_arguments(tmp_path):
    _write(tmp_path, {"a.j2": "{% include 'b.j2' %}", "b.j2": "B{{ x }}"})
    refused = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"a": "a.j2"})
    with pytest.raises(PromptTemplateRenderError, match="attempted disallowed include: b.j2"):
        refused.render("a", {"x": 1})
    allowed = JinjaPromptTemplateProvider(
        template_dir=str(tmp_path), registry={"a": "a.j2"}, include_allowlist=frozenset({"b.j2"})
    )
    assert allowed.render("a", {"x": 1}) == "B1"
    with pytest.raises(PromptTemplateNotFoundError, match=r"unknown prompt template: 'zz' — known: \['a'\]"):
        allowed.render("zz")
    with pytest.raises(PromptTemplateNotFoundError):
        allowed.render(3)
    with pytest.raises(TypeError):
        allowed.render("a", {1: 2})


def test_a_changed_template_is_reloaded(tmp_path):
    path = tmp_path / "t.j2"
    path.write_text("one", encoding="utf-8")
    provider = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"t": "t.j2"})
    assert provider.render("t") == "one"
    path.write_text("two", encoding="utf-8")
    stamp = time.time() + 5
    os.utime(path, (stamp, stamp))
    assert provider.render("t") == "two"


def test_current_date_is_injected_unless_given_or_disabled(tmp_path):
    _write(tmp_path, {"d.j2": "{{ current_date }}"})
    provider = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"d": "d.j2"})
    assert provider.render("d") == datetime.date.today().isoformat()
    assert provider.render("d", {"current_date": "x"}) == "x"
    off = JinjaPromptTemplateProvider(template_dir=tmp_path, registry={"d": "d.j2"}, inject_current_date=False)
    with pytest.raises(PromptTemplateRenderError, match="'current_date' is undefined"):
        off.render("d")


def test_allowlisted_loader_get_source(tmp_path):
    _write(tmp_path, {"macros.j2": "M", "leader_system.j2": "L", "secret.j2": "S"})
    loader = jinja_provider._AllowlistedFileSystemLoader(tmp_path)
    source, filename, uptodate = loader.get_source(None, "macros.j2")
    assert (source, filename, uptodate()) == ("M", str(tmp_path / "macros.j2"), True)
    assert loader.get_source(None, "leader_system.j2")[0] == "L"
    with pytest.raises(jinja2.TemplateNotFound):
        loader.get_source(None, "secret.j2")
    loader._allowed_for_include = frozenset({"secret.j2"})
    assert loader.get_source(None, "secret.j2")[0] == "S"
    with pytest.raises(jinja2.TemplateNotFound, match="not found in search path"):
        loader.get_source(None, "environment_manifest.j2")


# --------------------------------------------------------------------------
# The provider's `_env`, as a host that subclasses the provider uses it
# --------------------------------------------------------------------------

#: A host's override layer as it is written against the reference: a subclass
#: of the provider that compiles a body of its own through ``self._env``,
#: reads the bundled source through its loader and parses for ``jinja2.meta``.
#: The same program runs on the pin (in a child interpreter with the pinned
#: checkout first on ``sys.path``) and on the wheel.
OVERRIDE_PROGRAM = r'''
import json, sys
if sys.argv[1] == "pin":
    sys.path.insert(0, sys.argv[2])
from jinja2 import meta
from jinja2.exceptions import SecurityError, TemplateNotFound, TemplateSyntaxError, UndefinedError
from protocore.prompts import JinjaPromptTemplateProvider


class Overrides(JinjaPromptTemplateProvider):
    __slots__ = ()

    def render_body(self, body, context):
        try:
            template = self._env.from_string(body)
        except TemplateSyntaxError as exc:
            return ["parse", type(exc).__name__, str(exc)]
        try:
            return ["ok", template.render(**context)]
        except (UndefinedError, SecurityError, TemplateNotFound) as exc:
            return ["render", type(exc).__name__, str(exc)]
        except Exception as exc:
            return ["escaped", type(exc).__name__, str(exc)]


env = Overrides(inject_current_date=False)
ctx = {"who": "World", "d": {"a": 1, "b": [1, 2]}, "n": 3}
bodies = [
    "Hello {{ who }}", "{{ current_date is defined }}",
    "{% from 'macros.j2' import section %}{{ section is defined }}",
    "{% include 'environment_manifest.j2' ignore missing %}|",
    "{% include 'secret.txt' %}", "{% include '../x.j2' %}", "{% include 'leader_system.j2' %}",
    "{{ nope }}", "{{ who.nope }}", "{{ nope | default('D') }}", "{% if nope is defined %}Y{% else %}N{% endif %}",
    "{% if %}", "{% for x in d %}", "{{ who | nosuchfilter }}", "{{ who is nosuchtest }}",
    "{{ who.__class__ }}", "{{ ''.__class__.__mro__ }}", "{{ '{0.__class__}'.format(who) }}",
    "{% for k, v in d.items() %}{{ k }}={{ v }};{% endfor %}", "{% if true %}\n  yes\n{% endif %}\nend",
    "{{ d | tojson }}", "{{ n / 0 }}", "{% do d.update({}) %}", "trailing\n",
]
out = {"bodies": [env.render_body(body, ctx) for body in bodies]}
out["same_env"] = env._env is env._env
source = env._env.loader.get_source(env._env, "macros.j2")[0]
out["macros"] = source[:60]
try:
    env._env.loader.get_source(env._env, "secret.txt")
except TemplateNotFound as exc:
    out["forbidden"] = str(exc)
out["undeclared"] = sorted(meta.find_undeclared_variables(env._env.parse("{{ a }}{% set b = 1 %}{{ b }}{{ c.d }}")))
out["referenced"] = [str(x) for x in meta.find_referenced_templates(env._env.parse("{% include 'macros.j2' %}"))]
out["kwargs"] = env._env.from_string("{{ a }}-{{ b }}").render({"a": 1}, b=2)
print(json.dumps(out))
'''


def test_a_host_override_layer_renders_through_env_as_on_the_pin():
    import subprocess
    import sys

    root = Path(__file__).resolve().parents[3]
    fields = dict(
        line.split("=", 1) for line in (root / "export" / "UPSTREAM").read_text().splitlines()
        if "=" in line and not line.startswith("#")
    )
    pin = os.environ.get("PROTOCORE_PINNED_TREE") or str(root / "export" / "pinned" / fields["commit"].strip())
    answers = {}
    for side in ("pin", "wheel"):
        env = {k: v for k, v in os.environ.items() if k != "PYTHONPATH"}
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        done = subprocess.run([sys.executable, "-P", "-c", OVERRIDE_PROGRAM, side, pin],
                              capture_output=True, text=True, env=env)
        assert done.returncode == 0, done.stderr[-3000:]
        answers[side] = json.loads(done.stdout)
    assert answers["wheel"] == answers["pin"]


# --------------------------------------------------------------------------
# The provider as a native port
# --------------------------------------------------------------------------

_lane = getattr(__import__("protocore._rs", fromlist=["_rs"]), "_prompt_provider_lane", None)


@pytest.mark.skipif(_lane is None, reason="the test aid is built with feature rt-testing only")
def test_the_provider_is_registered_as_a_native_port(tmp_path):
    class Overriding(JinjaPromptTemplateProvider):
        __slots__ = ()

        def render(self, name, context=None):
            return "own"

    assert _lane(JinjaPromptTemplateProvider()) == "native"
    assert _lane(bundled_prompt_provider()) == "native"
    assert _lane(Overriding()) == "partial"
    customised = JinjaPromptTemplateProvider()
    customised._env.globals["company"] = "ACME"
    # A host that changed `_env` renders with Jinja2: not the crate's provider.
    assert _lane(customised) is None
    assert _lane(object()) is None
