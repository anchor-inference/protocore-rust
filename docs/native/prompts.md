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
`SandboxedEnvironment` with the reference's options and an `_AllowlistedFileSystemLoader`
over the provider's directory, registry and include allowlist, so `parse`, `lex`, the
loader and the syntax and filter checks of `compile` are Jinja2's own. `from_string`
compiles the source with Jinja2 (a body the reference refuses is refused with the same
exception, `TemplateSyntaxError` or `TemplateAssertionError`), then with the engine, and
returns a template whose `render` runs in the provider's native environment
(`JinjaPromptTemplateProvider::render_body` in the crate): the same loader, filters and
sandbox as a bundled template, no `current_date` added, and Jinja2's exceptions
(`UndefinedError`, `SecurityError`, `TemplateNotFound`, ...) raised unwrapped, as the
reference's render raises them. The native renderer does not read the object's
`globals`, `filters` or `tests`; `from_string(globals=..., template_class=...)` raises
`TypeError`. `get_template` is Jinja2's and renders with Jinja2.

## How it is checked

- `export/gate/golden_cases/prompts.py`, run in the reference environment, writes
  `export/gate/golden/prompts.jsonl`: every render call the pin's whole test suite makes
  (3 483 calls, 226 distinct, none left out) and 262 synthetic cases — the bundled
  templates over the edges of their contexts and short templates over whitespace
  control, values, filters, tests, methods, control flow, macros, includes and errors.
  Each case holds what the pin returned or raised.
- `crates/protocore/tests/golden_prompts.rs` replays all 488 cases on the crate: the
  same bytes, or the same exception class with the same message. Every recorded case
  and every case over a bundled template agrees; the 10 synthetic cases that do not are
  listed with their reason (below), and a listed case that starts to agree fails.
- `crates/protocore/tests/prompts_bundled.rs`: the compiled templates are the package's
  files byte for byte.
- `crates/protocore-py/tests/test_prompts_provider.py` (wheel venv): the golden cases
  through the Python surface, Python objects in the context side by side with a
  `SandboxedEnvironment` set up as the reference's, and the module surface.

## Known differences

None of these touches a bundled template or a context the pin's suite renders.

| Case | What differs |
|---|---|
| `~` with a float | the engine's own float text (`1e16` → `10000000000000000.0`); printing, `join`, `string`, `format` are Python's |
| `striptags`, `wordwrap` | not provided: the template fails to parse (loud) |
| method of str/list/dict named without a call | not a value: `is callable` is false |
| macro `varargs` / `kwargs` | not supported: the call raises `TypeError` (loud) |
| `.value` / `.name` of a `StrEnum` / `IntEnum` member | natively the member is its value: the attribute is undefined and StrictUndefined raises (loud); `member.value is defined` is false |
| `repr` of an enum member the template holds outside a context container | `'{!r}'.format(m)`, `m\|pprint`, a list the template builds (`{{ [m] }}`) show the value's repr (`'fast'`, not `<Mode.fast: 'fast'>`); a list or dict of the context that holds members stays the Python object and prints as Python does |
| an undefined value under the sandbox | `{{ who.__class__ }}` with `who` undefined: `UndefinedError` (`'who' is undefined`), the reference `SecurityError` on `StrictUndefined`; the formatter names it `'Undefined'`, not `'StrictUndefined'`; `{{ who\|tojson }}`: `UndefinedError` (wrapped by the provider), the reference lets `TypeError` escape. Loud on both |
| messages of some errors whose class agrees | parser text of syntax errors in included templates and of unknown tags inside a block; `TypeError` of mismatched operand kinds and of unpacking |

## Where it stopped

- `PromptTemplateError` lives in `prompts/jinja_provider.rs`: the contract module
  `contracts/prompts.rs` (another area's) has no Rust error type for it. Over the port
  the errors are `PortError`s with the contract's class names, so nothing above the
  provider depends on where the enum lives.
- Not provided: the `striptags` and `wordwrap` filters, the implicit `varargs` / `kwargs`
  of macros, Jinja2's `lipsum`, `cycler` and `joiner` globals. The filters fail the
  parse; the three globals are defined (`is defined` answers as on the reference, their
  internals are refused as the sandbox refuses them) and calling or printing one raises
  `TypeError`.
- Scalars of the host (`bind/prompts/host.rs`, `scalar_of_subclass`): a `StrEnum` /
  `IntEnum` / `IntFlag` member and a subclass of `str` / `int` / `float` with nothing of
  its own become their value, so `==`, `in`, `<`, `+`, dictionary keys, tests and
  filters answer as Python's. A list or dict of the context holding such a member stays
  the Python object (its items convert when taken out). A subclass that overrides a
  member of the builtin, or prints otherwise than its value (`class C(str, Enum)`),
  raises `TypeError` at render: as an object the engine's operators would not see its
  value, as its value it would print otherwise, and neither may render differently
  without an error. That holds whether or not the template uses it.

## Files

Every file this area owns matches a pattern of `export/owners.d/prompts.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/prompts.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/prompts.toml`, `export/gate/log_messages.d/prompts.toml`,
`export/gate/gate.d/prompts.toml` (its checks) and `export/facade/native.d/prompts.toml` (the
names the extension builds for its modules).
