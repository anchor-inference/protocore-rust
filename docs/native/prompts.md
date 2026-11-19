# Native port: area `prompts`

Prompts and templates (MiniJinja).

Written by this area only (`export/owners.d/prompts.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `protocore.prompts` and `protocore.prompts.jinja_provider` are native: every name of
  the two modules comes from the extension (`export/facade/native.d/prompts.toml`), no
  stand-in is left in them, and the seven upstream test files of the area pass on the
  wheel (81 of 81 nodes).
- The renderer is `crates/protocore/src/prompts/`: MiniJinja 3 configured as the
  reference's `SandboxedEnvironment(undefined=StrictUndefined, autoescape=False,
  keep_trailing_newline=False, trim_blocks=True, lstrip_blocks=True)`:
  - `jinja_provider.rs` — the registry (`BUNDLED_TEMPLATES`, the include allowlist), the
    templates compiled in (`BUNDLED_SOURCES`, for a native turn without the package on
    disk), `JinjaPromptTemplateProvider` over a directory (as Jinja2's
    `FileSystemLoader`: `..` refused, UTF-8, reloaded when the mtime changes) or over
    the compiled templates, the loader's allowlist, `current_date` injection, and the
    reference's three outcomes as `PromptTemplateError` (`NotFound`, `Render`,
    `Unwrapped { class, .. }` for what the reference lets escape: `TypeError`,
    `ZeroDivisionError`, Jinja2's `TemplateSyntaxError` of an included template, ...).
    Messages are the reference's: `'x' is undefined`, `'dict object' has no attribute
    'b'`, `parameter 'a' was not provided`, `access to attribute '__class__' of 'str'
    object is unsafe.`, `attempted disallowed include: <name>`, Jinja2's text for an
    unclosed block, an unknown filter or test (reported as a parse error, as Jinja2
    finds it when it compiles).
  - `env.rs` — the environment: the source as Jinja2's lexer sees it (newlines
    normalised, one trailing newline dropped, the newline after `{% raw %}` kept,
    `{% do %}` refused), `{{ x }}` written as Python's `str()`, the Python methods of
    dicts, strings and lists (`items`, `get`, `split`, `format` with the sandbox's
    attribute rule, ...), Jinja2's versions of `join`, `default`, `string`, `title`,
    `capitalize`, `trim`, `center`, `indent`, `truncate`, `wordcount`, `replace`,
    `round`, `int`, `float`, `escape`, `tojson`, `format`, `attr`, `pprint`,
    `filesizeformat`, `urlencode`, `xmlattr`, the tests `defined` / `undefined` /
    `callable`, the sandbox's `range` (`MAX_RANGE` 100 000), and MiniJinja's own
    additions removed (`split`, `lines`, `bool`, `chain`, `zip`, the `safe` and `int`
    tests, `debug()`).
  - `filters.rs` — Jinja2's `make_attrgetter` for the filters with `attribute=`
    (`map`, `sort`, `unique`, `min`, `max`, `sum`, `groupby`, `selectattr`,
    `rejectattr`, `join`): every item's path is read first, the item and then
    the attribute, and an item without it raises Jinja2's `UndefinedError`
    (`'str object' has no attribute 'x'`) where Jinja2's `StrictUndefined`
    would (a sort or `min`/`max` of fewer than two items compares nothing, a
    `default=` stands in, a `select`-like test that does not read an undefined
    gets it); then MiniJinja's filter runs on the items.
  - `text.rs` — `striptags` (MarkupSafe's `Markup.striptags` and Python's
    `html.unescape`; the tables are `html_entities.rs`, written from Python's
    `html.entities` by `gen_html_entities.py`, `--check` compares) and
    `wordwrap` (Python's `textwrap.wrap`, its `wordsep_re` chunking by hand,
    with the long-word break of the running interpreter: 3.13 stopped breaking
    an empty head off a full line).
  - What the interpreters word or classify differently is answered as the
    running one (`text_analysis::python_minor()`, set when the extension is
    imported): `ZeroDivisionError` texts (3.13 `float modulo by zero`, 3.14
    `division by zero` and `zero to a negative power`), the argument errors of
    `str.count` / `find` / `index` / `startswith` / `endswith` / `replace`
    (Argument Clinic from 3.13), `list.index` (3.14), and every `str` case
    mapping and class (`upper`, `lower` with the final sigma, `casefold`,
    `title`, `capitalize`, `isalpha` ... `isdecimal`, `repr`'s printable
    characters, `\w` of `wordcount` and `wordwrap`) by the interpreter's
    Unicode database (`text_analysis/tables.rs`). The golden files are
    `prompts.jsonl` (the reference) and `prompts-py3<minor>.jsonl` (the
    synthetic corpus on every other interpreter of the matrix).
  - `no_context.rs` — `{% import %}` / `{% from %}` without `with context`:
    MiniJinja ignores the marker, so the loader marks such an import and
    serves the template with each of its free names bound first to an
    undefined value (the macros close over it); messages give Jinja2's names.
  - `value.rs` — `OrderedMap` (a dict in insertion order), `HostObject` / `HostValue`
    (a host object reached as it is), Python's `str()` / `repr()` (floats as
    `repr(float)`, strings with Python's quoting and escapes).
  - `mod.rs` — `bundled_prompt_provider()`, the process-wide provider over the compiled
    templates.
  - `port.rs` — the provider as the turn's `ports::prompts::PromptTemplateProvider`
    (and `BundledPromptProvider`, the bundled one as a port value): a JSON context
    becomes the render context in its order; an error leaves as `PortError::Exception`
    with the class chain the reference raises (`PromptTemplateRenderError` →
    `PromptTemplateError` → `Exception`, `jinja2.exceptions.TemplateSyntaxError` →
    `TemplateError`, `ZeroDivisionError` → `ArithmeticError`, ...).
- The binding is `crates/protocore-py/src/bind/prompts.rs` (+ `prompts/host.rs`): the
  Python `JinjaPromptTemplateProvider` reads from `BUNDLED_TEMPLATE_DIR` (the package's
  `prompts/templates`) as the reference does; `_AllowlistedFileSystemLoader` keeps the
  reference's `get_source` (it is a native class, not a `jinja2.FileSystemLoader`
  subclass); `bundled_prompt_provider` caches in `protocore.prompts._BUNDLED`, as the
  reference does. Context values of the exact types `None`, `bool`, `int`, `float`,
  `str`, `list`, `tuple`, `dict` become native values; any other object stays a Python
  object behind `HostValue`, with the sandbox's `getattr` / `getitem`,
  `is_safe_attribute`, `is_safe_callable` and sandboxed `str.format`; an exception such
  an object raises leaves `render` as it is, as in the reference.
- `wrap_str_format`: a bound `format` / `format_map` of a string that an attribute lookup
  finds (`obj.fmt`, `obj|attr('fmt')`, `obj['fmt']` falling back to the attribute, a
  `StrEnum` member's `format`) is replaced by the sandbox's formatter, exactly where
  Jinja2 replaces it; an item of a container and a context variable are not, in either.
  The formatter walks a field's chain as `SandboxedFormatter.get_field` does: past an
  unsafe attribute it goes on with the sandbox's undefined, and the `SecurityError` names
  the last refusal. A `str` subclass gets its own type back (`str_type(vformat(...))`).
  A `Markup` string's format raises `SecurityError`: the reference escapes its arguments
  and the crate's formatter does not.

## The provider's `_env`

A host that subclasses the provider uses the reference's `self._env`: it compiles a body
of its own with `self._env.from_string(body).render(**ctx)` (an operator's override,
written against the bundled set: it imports `macros.j2` and includes partials), parses a
source with `self._env.parse` for `jinja2.meta`, and reads a file with
`self._env.loader.get_source(self._env, name)`. The native provider has the same
attribute (`bind/prompts/environment.py`, built once per provider): a real
`SandboxedEnvironment` with the reference's options and a loader over the provider's
directory, registry and include allowlist - an instance of the extension's
`_AllowlistedFileSystemLoader` that is also a `jinja2.FileSystemLoader`, with `get_source`,
`load` and `list_templates` - so `parse`, `lex`, `get_template`, `select_template`, the
loader and the syntax and filter checks of `compile` are Jinja2's own. `from_string`
compiles the source with Jinja2 (a body the reference refuses is refused with the same
exception), then with the engine, and returns a template whose `render` runs in the
provider's native environment (`JinjaPromptTemplateProvider::render_body` in the crate):
the same loader, filters and sandbox as a bundled template, no `current_date` added, and
Jinja2's exceptions (`UndefinedError`, `SecurityError`, `TemplateNotFound`, ...) raised
unwrapped, as the reference's render raises them. Any other attribute of the template
(`module`, `generate`, `blocks`, ...) is the body compiled by Jinja2.

The native renderer reads none of `_env`'s `globals`, `filters`, `tests`, `policies` or
options. So once a host changes any of them, replaces the loader or changes the loader's
search path or allowlist (`customised()`: the dicts are watched, the options and the loader
are set through watched setters), or calls `from_string(globals=..., template_class=...)`,
the provider renders with Jinja2 from then on - `from_string`, the templates it returned
and the provider's own `render` (the reference's `render`, restated in `reference_render`)
- and the provider is no longer a native port. Still different: `self._env` cannot be
assigned (the class is frozen: `AttributeError`, loud).

## The provider as a port

`register()` registers `JinjaPromptTemplateProvider` with `compat::native` as the
implementation of `IPromptTemplateProvider`: an instance hands out the crate's provider as
`Arc<dyn PromptTemplateProvider>`, unless its `_env` is customised (then it is a host
object). A Python subclass that overrides `render` is a partial port (compat's adapter).
The binding's tests check it through `protocore._rs._prompt_provider_lane`, a test aid
built with feature `rt-testing` only.

## How it is checked

- `export/gate/golden_cases/prompts.py`, run in the reference environment, writes
  `export/gate/golden/prompts.jsonl`: every render call the pin's whole test suite makes
  (3 483 calls, 226 distinct, none left out) and the synthetic cases — the bundled
  templates over the edges of their contexts and short templates over whitespace
  control, values, filters (the `attribute=` filters over a missing attribute,
  `striptags`, `wordwrap`), tests, methods, control flow, macros, includes, imports
  without context and errors. Each case holds what the pin returned or raised.
- `crates/protocore/tests/golden_prompts.rs` replays every case on the crate: the same
  bytes, or the same exception class with the same message. The cases that do not agree
  are listed with their reason, and a listed case that starts to agree fails.
- `crates/protocore/tests/prompts_bundled.rs`: the compiled templates are the package's
  files byte for byte.
- `crates/protocore-py/tests/test_prompts_provider.py` (wheel venv): the golden cases
  through the Python surface, Python objects, enum members and str subclasses in the
  context side by side with a `SandboxedEnvironment` set up as the reference's (rendered,
  or refused loudly), the port registration and the module surface.

## Known differences

None of these touches a bundled template or a context the pin's suite renders: no bundled
template has a `~`, no recorded context holds a float, an enum member or a str subclass.

| Case | What differs |
|---|---|
| `~` with a float the engine writes otherwise (`1e16`, `1e-05`, `nan`, `inf` as `10000000000000000.0`, `0.00001`, `NaN`) | loud where the float comes from the context: the binding refuses the render with `TypeError` (the line of the first `~`) when the template (or what it includes) has a `~` and the context - a name, a list/tuple/dict of it, or what a Python object of it hands out - holds such a float. **Silent** when the template computes the float itself (`'x' ~ (2.5 * 1e16)`); the engine's `~` cannot be hooked. Printing, `join`, `string` and `format` are Python's |
| `is callable` of a value the engine has as undefined (`s.upper`, a missing name) | loud: `TypeError` (Jinja2 has the method, or `StrictUndefined`, which is callable) |
| macro `varargs` / `kwargs`, extra arguments | loud: the call raises `TypeError` (the message differs) |
| `xs\|map(attribute='missing')` printed as a list or counted | loud: `UndefinedError` at once; Jinja2 hands on `StrictUndefined`s that print as `Undefined` and fail only when used |
| an enum member or a `str` / `int` / `float` subclass the reading cannot place | loud: `TypeError` naming the use; see "Values that are not their own value" |
| `'%s' % x` (the `%` operator on a string) | loud: the engine has no string `%` (`TypeError`) |
| an undefined value under the sandbox | `{{ who.__class__ }}` with `who` undefined: `UndefinedError` (`'who' is undefined`), the reference `SecurityError` on `StrictUndefined`; `{{ who\|tojson }}`: `UndefinedError`, the reference `TypeError`. Loud on both |
| messages of some errors whose class agrees | parser text of syntax errors in included templates and of unknown tags inside a block; `TypeError` of mismatched operand kinds, of unpacking and of a macro call with too many arguments |
| `issubclass(jinja_provider._AllowlistedFileSystemLoader, jinja2.FileSystemLoader)` | false (a native class); the loader `_env` has is an instance of both |
| a template file rewritten within the file system's mtime granularity | as on the reference: both reload by mtime equality, so either may render the old text (a race of the probe, not a difference) |

## Where it stopped

- `PromptTemplateError` lives in `prompts/jinja_provider.rs`: the contract module
  `contracts/prompts.rs` (another area's) has no Rust error type for it. Over the port
  the errors are `PortError`s with the contract's class names.
- Not provided: Jinja2's `lipsum`, `cycler` and `joiner` globals (defined, so `is defined`
  answers as on the reference; calling or printing one raises `TypeError`), the implicit
  `varargs` / `kwargs` of macros, `~` of a computed float as Python writes it. These need
  the engine itself changed; MiniJinja is used as published.
- Scalars of the host (`bind/prompts/host.rs`, `scalar_of_subclass`): a `StrEnum` /
  `IntEnum` / `IntFlag` member and a subclass of `str` / `int` / `float` with nothing of
  its own become their value, so `==`, `in`, `<`, `+`, dictionary keys, tests and
  filters answer as Python's. A list or dict of the context holding a member stays the
  Python object (its items convert when taken out).

## Values that are not their own value

A member of a `(str, Enum)` class, or a subclass of `str` / `int` / `float` that overrides
a method of the builtin or prints otherwise than its value, answers operators with its
value and printing with its own text. A `StrEnum` / `IntEnum` member answers operators
and printing with its value and `.value` / `.name` as a member. Natively such a value is
either the Python object (printing, attributes, items, methods and `str.format` are
Python's; the engine's operators do not see its value) or its value (operators and
printing are Python's; there is no `.value` / `.name`). Neither form matches the
reference everywhere. So when the context holds such a value, or a Python object or
container that may hand one out, the provider first reads the template and every template
it includes, imports or extends (`context_uses` in `bind/prompts/environment.py`).

The reading records uses against *origins* - the places the conversion sees a value come
from: a context name, an attribute of a Python object (by name), an item, an iteration,
the result of a call. It follows a value from its origin through everything that hands it
on unchanged: a `set` / `with` name, a loop variable (into a template the loop includes
too), `loop.previtem` / `nextitem`, `|default`, `and` / `or` / `if`-`else`, `|first`,
`|last`, `|min`, `|max`, `|random`, `|attr('x')`, the filters that build a list of the
items (`|sort`, `|unique`, `|list`, `|reverse`, `|select`, `|reject`, `|selectattr`,
`|rejectattr`, `|map(attribute=...)`), a list or tuple the template builds, a macro's
default argument, `str.format` fields of a literal string, a template included, imported
or extended by a literal name (or a literal list of names). A name set anywhere stands for
every value it is ever set to; an attribute for every object it is read on. Each use is:

- *neutral*: printed, joined with `~`, tested for truth or with `is defined` / `is none`,
  iterated, `|string`, `|join`, `|length`, a `str` method, indexed;
- *object*: `.value`, `.name`, any attribute that is not a `str` method (another member,
  an attribute of its own), a sandboxed `.format`, formatted by `str.format` / `format_map`,
  `|pprint`, `%r` of `|format`, printed inside a list;
- *value*: an operator, a comparison, a value-reading test or filter, an argument of a
  filter, compared or added by a filter;
- *opaque*: what the reading does not follow - an argument of a macro or method call,
  `caller(...)`, `namespace(...)`, `loop.cycle(...)`, a dict the template builds, a
  namespace attribute, `|batch`, `|slice`, `|groupby`, `|dictsort`, `|items` and filters
  it does not know, `is sameas` / `is iterable` and tests it does not know.

What the reading cannot see at all makes every origin opaque: an include, import or extends
by a computed name, a template Jinja2 cannot parse, `*args` / `**kwargs`. A lookup by a name
it cannot see (`|attr(name)`, `attribute=` computed, `str.format` of a computed string)
makes every attribute and every item opaque.

The conversion (`context_values` in `bind/prompts.rs` for a context name, `to_value_at`
in `host.rs` for an attribute, an item, an iteration or a call result; both through
`form_for`) then picks:

| Value | Uses of its origin | Form |
|---|---|---|
| subclass that is not its value | only neutral / object | the Python object (prints as on the reference) |
| subclass that is not its value | any value or opaque use, or every origin opaque | `TypeError` naming the use |
| enum member | no object use | its value |
| enum member | object uses, no value / opaque use | the Python object |
| enum member | object and value use, an opaque use, or every origin opaque | `TypeError` naming both uses |

So the reading can refuse more than it needs to (an over-approximation is always on the
side of a refusal), and a value it lets through answers every use the template makes of it
as on the reference: the review's 23 silent templates and the probes of
`review-scratch8/9/10` and of this area render as the pin or raise. What an attribute
lookup on a Python object raises escapes the render, as on the reference.

Readings are kept per provider (`_Reading` objects in a dict on the provider, at most 256),
by the template file (or a body's source) and the context names read for, with the
loader's up-to-date checks of every file read: a render reuses one without reading the
template from disk while the files are unchanged. A cold reading of the 19 bundled
entry templates takes about 8 ms in all; the cost falls only on renders whose context
holds something other than plain data (or a float `~` would write otherwise).

## Files

Every file this area owns matches a pattern of `export/owners.d/prompts.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/prompts.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/prompts.toml`, `export/gate/log_messages.d/prompts.toml`,
`export/gate/gate.d/prompts.toml` (its checks) and `export/facade/native.d/prompts.toml` (the
names the extension builds for its modules).
