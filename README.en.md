# protocore-rust

A native Rust implementation of the [`protocore`](https://github.com/anchor-inference/protocore)
agent core, shipped as a Python package that replaces it. The import name
stays `import protocore`; the distribution name is `protocore-rust`.

It follows upstream `2.0.0a26` (commit `5e0f073`, recorded in
[`export/UPSTREAM`](export/UPSTREAM)): the same agent loop, the same contracts,
the same snapshot format. The turn itself runs in Rust, on a tokio runtime
owned by the extension, not in the interpreter. Python code that works against
`protocore` keeps working: engine, tools, hooks, stores, snapshots, `query()` and
`resume()` have the upstream API.

> Русский: [`README.md`](README.md) · Migration: [`docs/migration.md`](docs/migration.md) ·
> Changelog: [`CHANGELOG.md`](CHANGELOG.md) · Deviations and compatibility details:
> [`docs/native.md`](docs/native.md), [`docs/substitution.md`](docs/substitution.md)

## Status

<!-- bench:final -->

Alpha (`Development Status :: 3 - Alpha`), version `2.0.0a26`, licence MPL-2.0.

Compatibility is measured, not claimed: the gate runs the **unchanged upstream
test suite** of the pinned commit against the installed wheel. Result at
`454259bd`:

| | nodes |
|---|---|
| the upstream suite | 4 915 |
| pass on the wheel | **4 878** |
| read the pin's *source text* and cannot say anything about a wheel (`source_shape`; 21 have a substitute test that checks the same property on the crate or the installed package, 8 in two test files of the `integration` area have none yet) | 29 |
| fail because of an accepted deviation, each with a substitute test (`excepted`) | 7 |
| reach a stand-in and stop (`stub`) | 1 |
| fail for no known reason (`open`) | 0 |

The 37 nodes that do not pass as written are classes, not unknowns. They are
listed, with the reason and the substitute, in [`docs/native.md`](docs/native.md)
and [`docs/native/gate.md`](docs/native/gate.md). The gate's own verdict at that
commit is still `RED (honest)` for exactly these classes: it does not call the wheel
equal to the reference while an excepted, stub or substitute-less node remains. Source:
the upstream block of the gate log at `454259bd`.

<!-- bench:final -->
Names of the pin that have no native translation (internal helpers and the turn
policy classes the native turn applies itself; 394 once all 170 modules are imported) are importable but
raise `protocore._rs.UnbuiltError` on use, so a gap is a loud error and never a
silent difference. `protocore._rs.unbuilt_names()` lists them,
`protocore._rs.unbuilt_hits()` counts how often one was touched.

## Requirements

- Python **3.12 or newer** (CPython; one `abi3` wheel serves 3.12, 3.13, 3.14).
- Linux, `manylinux_2_28`, **x86_64** and **aarch64**. Other platforms: build
  from source (below).
- Runtime dependencies: `pydantic>=2.7`, `typing-extensions>=4.12`, `jinja2>=3.1,<4`.
  Extras `openai` and `mcp` add `httpx>=0.27` for the Python OpenAI-compatible
  adapter and the MCP client, which stay Python.

## Install

`protocore-rust` is **not on PyPI** and is not going to be: `pip install
protocore-rust` finds nothing, or someone else's package of that name. You install
a wheel file, either from the artifacts of a release or built locally. Only one of
the two distributions may be installed in an environment: both own the top-level
package `protocore`.

**From a release.** A tag `v<version>` starts the `release` workflow, which keeps
as the run's artifact `release-v<version>` (90 days): the wheels
`protocore_rust-<version>-cp312-abi3-manylinux_2_28_x86_64.whl` and
`...-manylinux_2_28_aarch64.whl`, the source archive `protocore_rust-<version>.tar.gz`
and `SHA256SUMS`. You need read access to the repository.

```bash
gh run download <run-id> --repo <owner>/protocore-rust -n release-v2.0.0a26 -D release   # or take the zip from the run's page
cd release
sha256sum --ignore-missing -c SHA256SUMS     # every file you kept must say OK; stop on anything else
cd .. && pip uninstall protocore
pip install release/protocore_rust-2.0.0a26-cp312-abi3-manylinux_2_28_x86_64.whl
```

Check the sums before the first `pip install`, on the machine that installs: a wheel
whose line in `SHA256SUMS` says `FAILED`, or that has no line, is not installed.

**Built locally.** `scripts/gate_manylinux.sh` builds the same wheel the release
ships (Docker; `--arch aarch64` cross-compiles) and leaves it in
`target/manylinux/wheels/<arch>/release/`. Without Docker, `maturin build --release`
(Rust 1.98 from `rust-toolchain.toml`, and `maturin`) builds a wheel for this
machine; its platform tag is the machine's glibc, not `manylinux_2_28`. Record
`sha256sum` of a wheel you copy to another machine and check it there.

```bash
scripts/gate_manylinux.sh
pip uninstall protocore
pip install target/manylinux/wheels/x86_64/release/protocore_rust-2.0.0a26-*.whl
```

Check what you got:

```python
import protocore, protocore._rs
print(protocore.__file__, protocore._rs.__file__)   # the extension must be the compiled module
```

## A turn

The example uses the in-memory adapters, which are native classes with the
upstream API. It is the upstream README example; on this wheel it prints the
same event sequence as on `protocore`.

```python
import asyncio

from protocore import (
    Message, MessageRole, StopReason, TextBlock, default_runtime_constants,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
    InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry,
)


async def main() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_response(text="Hello from Protocore.", stop_reason=StopReason.end_turn)

    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-1",
            tenant_id="default",
            session_id="sess-1",
            model_name="smoke-model",
            rc=default_runtime_constants(),
        ),
        llm_provider=llm,
        tool_registry=InMemoryToolRegistry(),
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="Say hello.")])
    async for event in engine.run(message):
        print(event.type)
    print("final state:", engine.state)


asyncio.run(main())
```

Output:

```text
state_changed
hook_fired
message_start
tool_surface_advertised
content_block_start
content_block_delta
content_block_stop
message_stop
final state: completed
```

## A turn with a tool

The first queued model reply asks for the tool, the second answers after the
result. A tool is a function under `@tool`, registered by calling the decorated
object.

```python
import asyncio

from protocore import (
    Message, MessageRole, StopReason, TextBlock, ToolContext, ToolResult,
    default_runtime_constants, tool,
)
from protocore.runtime.query_engine import QueryEngine, QueryEngineConfig
from protocore.tests_support.adapters import (
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
    InMemoryLLMProvider, InMemorySkillStore, InMemoryToolRegistry,
)


@tool(name="echo", description="Echo back the input.")
async def echo(context: ToolContext, text: str) -> ToolResult:
    return ToolResult(tool_call_id="call-1", content=text)


async def main() -> None:
    llm = InMemoryLLMProvider()
    llm.queue_tool_call_response(
        tool_call_id="call-1", tool_name="echo", tool_input={"text": "ping"}
    )
    llm.queue_response(text="The tool said: ping", stop_reason=StopReason.end_turn)

    registry = InMemoryToolRegistry()
    registry.register(echo())

    engine = QueryEngine(
        config=QueryEngineConfig(
            run_id="run-2", tenant_id="default", session_id="sess-2",
            model_name="smoke-model", rc=default_runtime_constants(),
        ),
        llm_provider=llm,
        tool_registry=registry,
        event_stream=InMemoryEventStream(),
        hook_manager=InMemoryHookManager(),
        skill_store=InMemorySkillStore(),
        blob_store=InMemoryBlobStore(),
    )
    message = Message(role=MessageRole.user, content_blocks=[TextBlock(text="Echo ping.")])
    async for event in engine.run(message):
        print(event.type)
    print("final state:", engine.state)


asyncio.run(main())
```

The event sequence has `tool_use_start` … `tool_use_stop`, `tool_result`, then a
second `message_start` for the answer, and ends with `final state: completed`.

## Providers: native or Python

Where the model call runs decides whether the turn needs the interpreter for it.

| Provider | Where it runs | Interpreter during the call |
|---|---|---|
| `protocore.native.openai.NativeOpenAICompatibleProvider` | HTTP client (`reqwest`) and SSE reading in the extension, on the runtime's workers | none; only the callbacks you pass (`on_usage`, `on_failure`, `admission`, `pricing`, `image_loader`) run Python, in the task that awaits the provider |
| `protocore.providers.openai_compat.OpenAICompatibleProvider` (upstream's, `httpx`) | Python | one `__anext__` of the stream per delta (compatibility lane) |
| any Python object that implements `ILLMProvider` | Python | the same: each provider method is a call into Python |

The native provider takes the same `EndpointSpec` and the same arguments as the
Python one; switching is one line, and nothing switches by itself:

```python
from protocore.native.openai import NativeOpenAICompatibleProvider
from protocore.providers.openai_compat import EndpointSpec

provider = NativeOpenAICompatibleProvider(
    EndpointSpec(name="local", base_url="http://127.0.0.1:8000/v1", api_key="...")
)
```

What it does the same: request body (values and key order), headers, SSE reading,
deltas, usage, the classification of every refusal, the first-byte resend, the
structured-output path, the counting routes (vLLM, llama.cpp). The parity check
compares it with the pinned adapter on 206 scenarios against one fake server
(206 equal), and the pin's own provider tests pass on it (188 of 189 nodes, one
excepted); see [`docs/native/native-provider.md`](docs/native/native-provider.md).
Differences: TLS roots are the system's (not `certifi`'s), `socks5` proxies are
not supported, there is no write or pool timeout. A host-supplied
`httpx.AsyncClient` can be passed as `client=`.

Tools, hooks, policies, stores and other plain Python objects you give an
engine are called on the event loop's thread, in the task that consumes the
turn; the turn waits for them without holding a lock. Objects marked
`protocore.native.thread_safe` may be called on a worker thread.

## Environment variables

Read once per process. Defaults are right for most hosts.

| Variable | Meaning | Default |
|---|---|---|
| `PROTOCORE_TOKIO_WORKERS` | Worker threads of the tokio runtime that drives turns. The runtime is built lazily at the first turn, and rebuilt in a child after `fork()`. A value that is not a positive integer is a `ValueError` at the first turn. | `min(CPUs, 4)` |
| `PROTOCORE_RT_SPIN_US` | Microseconds a side of the loop/worker hand-off spins before it sleeps. `0` turns spinning off. An unparsable value is the default. | `50` |
| `PROTOCORE_RT_INLINE_MAX_HISTORY` | A turn whose history has fewer messages than this is polled by the consumer's task on the loop's thread; from this length on it is polled by the runtime only, so the loop is never held for a long fold. `0` never polls inline. An unparsable value is the default. | `3072` |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, `SSL_CERT_DIR` | Read by `NativeOpenAICompatibleProvider` as `httpx` reads them, unless `HttpOptions(trust_env=False)`. | – |

`PROTOCORE_RT_WAKEUP=threadsafe` exists only in builds with the `rt-wakeup-fallback`
feature (the gate's test wheel). A release wheel does not read it.
`protocore._rs.runtime_info()` returns the process counters of the bridge
(`drives_native`, `drives_total`, `inline_host_calls`, ...).

## Performance

<!-- bench:final -->

Measured by `bench/turn_bench.py` and judged by `bench/bench_gate.py` against
four approved targets. Setup: in-memory adapters, a synthetic history of
400-character messages, Python 3.12.13, x86_64, pinned to 4 cores. Median of the
samples of the gate run at `454259bd` (file `bench.json` of the gate); the
reference column is the pinned upstream core in the same scenarios
([`bench/baseline.json`](bench/baseline.json), recorded 2026-11-03).

| Scenario | Target | pinned `protocore` (a26) | this wheel |
|---|---|---|---|
| turn, text only, history 0 / 1 000 / 3 000 messages | ≤ 5 ms at every size | 3.50 / 149.4 / 442.7 ms | 1.11 / 1.62 / 2.58 ms |
| turn with one tool call, history 0 / 1 000 / 3 000 | ≤ 5 ms at every size | 4.79 / 174.9 / 549.7 ms | 2.04 / 2.42 / 3.88 ms |
| longest time one callback holds the event loop during a 3 000-message turn | ≤ 2 ms | 386.7 ms | 0.99 ms |
| second `snapshot()` of a 3 000-message engine | ≤ 5 ms | 21.3 ms | 4.62 ms |
| anonymous memory (`RssAnon`) after 20 runs against after the history | within ±10 % | 40.3 → 235.3 MiB (+484 %) | 47.2 → 49.6 MiB (**+5.2 %**) |

All four targets pass (`bench REPORT (turn pass; loop pass; snapshot pass; memory pass)`).
The turn time does not grow with the history; the reference's does. These are
in-memory adapters: with a real model the network and the model dominate, and
what the wheel removes is the interpreter's share of every turn and the stalls
it put on the event loop. The numbers vary with machine load (re-runs on a busy
host gave 2.7–3.1 ms for the 3 000-message text turn); the gate keeps the
targets, not the third digit. To measure on your machine see
[`docs/native/gate.md`](docs/native/gate.md#benchmarks-bench).

## What stays Python

By design the facade keeps in Python what is the interpreter's own machinery:
the hook dispatcher and its specs, the prompt template provider, the `@tool`
decorator, the MCP client and the pure-Python OpenAI-compatible adapter. The
types (`Message`, `ToolResult`, `RuntimeConstants`, ...) are native classes with the
upstream attributes and `model_dump`/`model_validate`.

## Layout

```text
crates/protocore/        the core: types, contracts, the turn; no PyO3
crates/protocore-openai/ the OpenAI-compatible provider over reqwest
crates/protocore-py/     cdylib protocore._rs and the PyO3 binding
python/protocore/        the import facade (generated from the pin)
export/                  the pin, the source map, the gate and its scanners
bench/                   benchmarks and the approved targets
docs/                    migration, compatibility, design and per-area notes
```

API documentation of the crates: `cargo doc --no-deps -p protocore -p protocore-openai`.

## More

- [`docs/migration.md`](docs/migration.md): moving from `protocore`, rolling back.
- [`docs/native.md`](docs/native.md): what is native, accepted deviations.
- [`docs/substitution.md`](docs/substitution.md): what the drop-in promises Python.
- [`docs/export.md`](docs/export.md): how the upstream is translated and how a later commit is replayed.
- [`CHANGELOG.md`](CHANGELOG.md), [`SECURITY.md`](SECURITY.md), [`CONTRIBUTING.md`](CONTRIBUTING.md).

## Licence

Mozilla Public License 2.0, see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE). The
translated files are Modifications of MPL files. Crates linked into the extension
keep their licences: [`THIRD_PARTY_LICENSES`](THIRD_PARTY_LICENSES).
