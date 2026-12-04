# Moving from `protocore` to `protocore-rust`

`protocore-rust` installs the same top-level package, `protocore`, at the same
version (`2.0.0b9`). A host changes the distribution it installs, not its
imports. This page says what to expect, how to check your own code before you
switch, and how to go back.

## 0. Installing the wheel

`protocore-rust` is not on PyPI and will not be published there. A plain
`pip install protocore-rust` finds nothing (or a package that is not this one), so the
wheel comes as a file: from the GitHub Release of a tag, or built locally. The
commands are in the "Install" section of [`../README.en.md`](../README.en.md); the
short form:

```bash
# the Release of the tag v2.0.0b9: five wheels, the source archive, SHA256SUMS and manifest.json
base=https://github.com/anchor-inference/protocore-rust/releases/download/v2.0.0b9
curl -fL -O "$base/protocore_rust-2.0.0b9-cp312-abi3-manylinux_2_28_x86_64.whl" -O "$base/SHA256SUMS"
sha256sum --ignore-missing -c SHA256SUMS   # OK for every file you keep
pip install protocore_rust-2.0.0b9-cp312-abi3-manylinux_2_28_x86_64.whl

# or build the release wheel yourself (Linux: Docker; --arch aarch64 cross-compiles)
scripts/gate_manylinux.sh   # -> target/manylinux/wheels/x86_64/release/
```

Check the sums on the machine that installs, before `pip install`; a file whose line
says `FAILED` or is missing from `SHA256SUMS` is not installed (on macOS `shasum -a 256
--ignore-missing -c SHA256SUMS`, on Windows `Get-FileHash` against the file's line). The
wheels are `abi3` (CPython 3.12, 3.13, 3.14 and 3.15), one per platform:
`manylinux_2_28_x86_64`, `manylinux_2_28_aarch64`, `win_amd64`, `macosx_11_0_arm64` and
`macosx_10_12_x86_64`; each was smoke-tested on its own platform before the Release was
made. A requirement may name a file by its address with its sum,
`protocore-rust @ <address>#sha256=<sum>`, and pip refuses bytes that differ. The source
archive needs Rust 1.98 and `maturin`. Install the wheel into the environment that has
no `protocore`, or after `pip uninstall protocore`.

The wheel is the distribution `protocore-rust`, and it also answers as the distribution
`protocore`: it installs `protocore-<version>.dist-info/METADATA` (name, version,
requirements and extras of the package; no file list) next to its own record, and its
`METADATA` says `Provides-Dist: protocore`. So `importlib.metadata.version("protocore")`
returns `2.0.0b9`, `protocore[testing]` has its `pytest` and `pytest-asyncio`, and a
requirement `protocore==2.0.0b9` is met by what is installed. The record has no `RECORD`
on purpose: a tool that wants to replace `protocore` with another version stops with
"no RECORD file was found" instead of unpacking files over the wheel's. Uninstalling
`protocore-rust` removes it. A host whose resolver builds the environment itself needs
the recipe in section 5.

## 1. What stays the same

- Every module of the pin imports: 170 of 170 (the pin's 169 and
  `protocore._native`). `from protocore.runtime.query_engine import QueryEngine`,
  `from protocore.runtime.query import query, resume`, the contract types, the
  in-memory adapters and the tool decorator are the same names with the same
  signatures.
- The unchanged upstream suite of the pinned commit passes on the wheel: 4 916 of
  4 952 nodes (see section 3 for the other 36).
- Event taxonomy (`type`, `run_id`, `payload`), the order of events, and the text
  the model is asked with. A snapshot written by `protocore` resumes on this
  wheel, and the other way round, and the next request to the model carries the
  same messages. The gate holds this by a snapshot corpus (148 payloads) and
  1 544 recorded snapshot cases from the pin. Snapshots differ between the two only
  in what is time- or random-valued (timestamps, ids).
- Pydantic stays a dependency; `model_dump`, `model_validate`, `model_copy` and
  the JSON schema of the types work as on the pin.
- A wrong value in a native model raises `pydantic.ValidationError` with one error
  per field, as on the pin: `errors()` has `type` (`missing`, `extra_forbidden`,
  `string_type`, ...), `loc`, `msg`, `input`, `ctx` and `url`, in the pin's order, so a
  host that builds an HTTP 422 from `errors()` gets the same body. The constructor,
  `model_validate` and `model_validate_json` agree. A valid input pays nothing for
  this.
- A wrong argument of a native function, method or constructor (too many positional
  arguments, a missing one, an unknown keyword) raises `TypeError` before the call does
  anything, with the interpreter's text where the call takes the pin's signature. The
  few places where PyO3 words the message itself are listed in [`native.md`](native.md),
  "Silent differences the owner decides on".
- The engine and the objects it holds take part in the cyclic garbage collector, as
  Python objects do: an engine that refers to a provider, a tool or a dispatcher which
  refers back to the engine is collected when the last outside reference goes, not
  kept for the life of the process. An engine is never collected under its own running
  turn.
- Python `ILLMProvider` implementations, tools, hooks, stores and policies you
  wrote keep working. They run on the event loop's thread, in the task that
  consumes the turn. A provider written in Python is the compatibility lane:
  one call into Python per streamed delta.

What changes is where the turn runs: in Rust, on a runtime of its own, with the
event loop released between events. See [`../README.en.md`](../README.en.md),
"Performance" and "Environment variables".

## 2. What refuses loudly

A difference is gone (fixed to match the pin), accepted and loud (the table
below), or silent and listed for the owner in [`native.md`](native.md), "Silent
differences the owner decides on"; a silent difference that is not on that list is a
defect.

| You do | You get |
|---|---|
| use a name of the pin that has no native translation (none at this writing: `unbuilt_names()` is empty with every module imported) | `protocore._rs.UnbuiltError` (a subclass of `NotImplementedError`), naming the object. `protocore._rs.unbuilt_names()` lists all of them; `unbuilt_hits()` counts the touches. |
| replace a part the native turn calls directly (a tier function of the context manager, `fire_lifecycle`, `estimate_request_prompt_tokens`, a method of the engine's context manager other than its compaction) | `UnbuiltError` at the replacement or when the next turn opens |
| change a `dict` or `list` nested *inside* a value the engine holds in place | `UnbuiltError` naming it; assign a changed copy instead |
| assign to an engine attribute the native state cannot hold | `UnbuiltError` naming the slot; nothing is stored |
| write to `InMemoryBlobStore._store` or `InMemoryEventStream._streams` | `TypeError` (they are read-only views of the native adapters) |
| put a value into a snapshot that JSON or the pin's schema cannot take (a float outside the finite set, an integer beyond `i64`) | `TypeError`, `OverflowError` or `SnapshotError`, naming the field ([`native/snapshot.md`](native/snapshot.md)) |
| use `socks5` proxies with `NativeOpenAICompatibleProvider` | the request fails; use the Python provider for such a proxy |
| call `inspect.getsource` on a native method of the engine | `TypeError`: a native method has no Python source |
| hand the engine a builtin `list` or `dict` that something else still refers to (`engine._steer_queue = rows` while `rows` is a variable; a dict put into `profile_audit`; `_last_request_manifest = manifest`) | `protocore._rs.CopiedContainerWarning`, naming the attribute. The engine keeps a typed copy, so a later `rows.append(x)` no longer reaches it, as it would on the pin. A temporary (`engine._steer_queue = [*queue, item]`, `list(...)`, a row written in the call) is taken without a word. To silence it: assign a copy and drop your alias, or `warnings.filterwarnings("ignore", category=protocore._rs.CopiedContainerWarning)`. To make it an error: `-W error::protocore._rs.CopiedContainerWarning`. |
| meet a bug of the native code that panics (a Rust `panic!`) | `pyo3_runtime.PanicException`, a subclass of `RuntimeError`, so `except Exception` catches it; its text ends with where it happened (`panicked at file:line:col`). A panic in a turn ends that turn with it; the loop, the runtime and the process keep serving. Report it with the text. |

## 3. Accepted deviations

The full list, with the reason for each, is the section "Deviations from the pin
that are accepted" of [`native.md`](native.md); the area pages under
[`native/`](native/) have a "Known differences" part each. The ones a host is most
likely to meet:

- **A task on the loop sees the engine between the stretches of a turn,** never half
  of one, but it can see the state *before* the stretch that is currently running
  (a history without the message being built). The pin cannot show that, because
  its stretches never yield.
- **An async iterator of the native turn is not an async generator:**
  `inspect.isasyncgen` is false and there is no `asend` or `athrow`.
- **Order of host calls in a `gather`:** the branches of a parallel tool round are one
  host task per call, so `asyncio.current_task()` differs between two calls of one
  branch, and the host sees the calls of different branches in a different order.
- **Sets** reach tool metadata as sorted lists. `classified_reason` of the terminal
  error event is always a string.
- **A replaced tier of the context manager that returns** is not carried: the pass works
  on its own copy. One that raises is carried in full, as on the pin.
- **Tests that read the pin's source text** (29 nodes, `source_shape`) and the 7 nodes
  that call `inspect.getsource` on a native method (`excepted`) cannot judge the wheel.
  Each of the 7 and of the 29 has a substitute test that checks the same property
  (`export/source_shape_exceptions.toml`, `export/gate/native_exceptions.d/`).
- **Rust's Unicode tables** for case folding and `\s` under `IGNORECASE`; the
  stemmers are checked against golden files recorded on the pin.
- **The native OpenAI provider** uses the system TLS roots, not `certifi`'s; it has no
  write or pool timeout ([`native/native-provider.md`](native/native-provider.md)).

No node stops on a stand-in (`stub`); one that did would be counted, not hidden.

## 4. Check your own code before you switch

Run your own test suite twice, once per implementation, in two environments, and
compare the results.

```bash
# the reference
uv venv .venv-ref && uv pip install -p .venv-ref protocore==2.0.0b9 pytest pytest-asyncio
# the wheel (a file from section 0, checked against SHA256SUMS; not on PyPI)
uv venv .venv-rust && uv pip install -p .venv-rust release/protocore_rust-2.0.0b9-*.whl pytest pytest-asyncio
# add your own dependencies to both, then
.venv-ref/bin/python  -m pytest your_tests -q   > ref.log  2>&1
.venv-rust/bin/python -m pytest your_tests -q   > rust.log 2>&1
```

A test that fails only on the wheel, with `UnbuiltError` in its traceback, touches
one of the names in section 2. Anything else that differs is a defect worth a
report: keep the test, the two logs and the output of

```python
import protocore, protocore._rs
print(protocore.__file__, protocore._rs.__file__, len(protocore._rs.unbuilt_names()))
```

To watch for stand-ins in a running service, log
`protocore._rs.unbuilt_hits()` (it only moves when something touched a stand-in)
and `protocore._rs.runtime_info()` (`drives_native` against `drives_total` shows how
many turns ran on the native engine).

Tips for the first runs:

- A host that forks (gunicorn, a preloaded server) is fine: the runtime is built at
  the first turn, in the process that runs it, and rebuilt in a child.
- Set `PROTOCORE_TOKIO_WORKERS` if your container limits CPU below the number of
  cores the process sees. The default is `min(CPUs, 4)`.
- Keep a Python provider while you migrate, and switch to
  `NativeOpenAICompatibleProvider` as a second, separate step: the call site is
  one line.

To reproduce the compatibility figures of the README yourself (pinned checkout,
two environments, the comparison per area), run `scripts/gate.sh`; the block it
prints is described in [`native/gate.md`](native/gate.md).

## 5. A host with its own `pyproject.toml` or lock

A host (or a library it installs) that lists `protocore==2.0.0b9`, `protocore[openai,mcp]==2.0.0b9`
or `protocore[testing]==2.0.0b9` makes a resolver fetch `protocore` from PyPI: it does
not read `Provides-Dist`, and when it installs both, the files of the two distributions
end up in one directory and the last writer wins. Make the resolver drop the requirement
on `protocore` and ask for `protocore-rust` instead, **with the same extras**: dropping
`protocore[openai]` drops `httpx` with it, and `protocore.providers.openai_compat` and
`protocore.mcp.http` then fail at import. `protocore-rust` has the pin's extras
(`openai`, `mcp`, `testing`, with the same requirements). The wheel is a file, so
`protocore-rust` names its path (the file from section 0, checked against `SHA256SUMS`).

Collect the extras first: every `protocore[...]` of the host and of the libraries it
installs (`uv tree --invert --package protocore`, `pipdeptree -r -p protocore`), and ask for
their union on `protocore-rust` below. The examples use `openai,mcp` for the runtime and
`testing` for the tests.

**uv project** (`pyproject.toml` + `uv.lock`):

```toml
[project]
dependencies = ["protocore-rust[openai,mcp]==2.0.0b9"]   # next to the host's other dependencies
[project.optional-dependencies]
test = ["protocore-rust[testing]==2.0.0b9"]              # what protocore[testing] gave

[tool.uv]
# "protocore" is dropped from every requirement of the lock, the host's and its libraries'.
override-dependencies = ["protocore ; sys_platform == 'never'"]

[tool.uv.sources]
protocore-rust = { path = "vendor/protocore_rust-2.0.0b9-cp312-abi3-manylinux_2_28_x86_64.whl" }
# or the Release's file by its address (uv locks its sha256):
#   { url = "https://github.com/anchor-inference/protocore-rust/releases/download/v2.0.0b9/<wheel>" }
# several platforms: a list of sources, each with a marker
#   [{ url = "<address>/<manylinux_2_28_x86_64 wheel>", marker = "sys_platform == 'linux' and platform_machine == 'x86_64'" },
#    { url = "<address>/<manylinux_2_28_aarch64 wheel>", marker = "sys_platform == 'linux' and platform_machine == 'aarch64'" },
#    { url = "<address>/<win_amd64 wheel>", marker = "sys_platform == 'win32'" },
#    { url = "<address>/<macosx_11_0_arm64 wheel>", marker = "sys_platform == 'darwin' and platform_machine == 'arm64'" },
#    { url = "<address>/<macosx_10_12_x86_64 wheel>", marker = "sys_platform == 'darwin' and platform_machine == 'x86_64'" }]
```

`uv lock && uv sync --extra test` installs `protocore-rust` and its extras' requirements (`httpx`, and
`pytest` with the `test` extra, ...),
no PyPI file of `protocore`; the lock may still list a `protocore` entry under
`[manifest] overrides`, which no environment installs. The host's own line
`protocore[openai,mcp]==2.0.0b9` can stay: the override drops it, and `protocore-rust[...]`
brings back what its extras asked for.

**uv pip, constraints files** (`requirements.txt` flows):

```bash
echo "protocore ; sys_platform == 'never'" > overrides.txt
uv pip install --override overrides.txt ./host \
    "protocore-rust[openai,mcp,testing] @ ./vendor/protocore_rust-2.0.0b9-cp312-abi3-manylinux_2_28_x86_64.whl"
uv pip compile requirements.in --override overrides.txt -o requirements.txt
# with `protocore-rust[openai,mcp] @ file:...` in the .in
```

**pip**, which has no way to drop a requirement (a constraints file only narrows): install the
wheel first, with the extras, and the host after it, in two commands, at the same version the
host asks for.

```bash
pip install "vendor/protocore_rust-2.0.0b9-cp312-abi3-manylinux_2_28_x86_64.whl[openai,mcp,testing]"
pip install ./host            # 'protocore[openai,mcp]==2.0.0b9' is "already satisfied"
```

Do not give pip the wheel and the host in one command: the resolver then fetches `protocore`
from PyPI as well, and which files win depends on the order of installation. A host that asks
for another version (`protocore==2.0.0a25`) makes pip stop with "Cannot uninstall protocore ...
no RECORD file was found"; the wheel is left as it was.

For production, build a fresh image (or a fresh virtual environment) with the recipe rather
than changing an environment in place that already holds the PyPI package.

Each recipe was run in a separate, empty virtual environment against a wheel built from this
tree, with `pip`, `uv pip` and a uv project whose host asked for `protocore[openai,mcp]==2.0.0b9`
and, for its tests, `protocore[testing]==2.0.0b9`; without the extras on `protocore-rust`
the uv recipes installed no `httpx` and the adapters failed at import. After either recipe
the check is (run it in the environment the host runs in; `packaging` comes with pip and pytest):

```python
import importlib.metadata as m, protocore, protocore._rs
from packaging.requirements import Requirement
assert m.version("protocore") == protocore.__version__
assert m.files("protocore") is None          # the record of the wheel, not PyPI's
# the adapters the host uses, with what their extras bring
import protocore.providers.openai_compat, protocore.mcp.http, protocore.native.openai
# every distribution that asks for protocore asks for this version
for dist in m.distributions():
    for line in dist.requires or []:
        req = Requirement(line)
        if req.name == "protocore":
            assert req.specifier.contains(protocore.__version__, prereleases=True), (dist.metadata["Name"], line)
```

`uv pip check` reports the record `protocore-<version>.dist-info` as "broken or incomplete
(unable to read `WHEEL` file)": the record has no files of its own, on purpose; `pip check`
reads it and finds nothing broken.

## 6. Rolling back

The two distributions are interchangeable at the same version, so rollback is a
reinstall; no data changes shape.

```bash
pip uninstall protocore-rust
pip install protocore==2.0.0b9
```

Snapshots written while the wheel was installed resume on `protocore`; snapshots
written by `protocore` resume on the wheel. Do not keep both installed at once:
both own the package `protocore`, and the last writer wins. (A host that applied
section 5 reverts it by removing the override and the `protocore-rust` lines.)
