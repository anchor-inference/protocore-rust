# Native OpenAI-compatible provider

`crates/protocore-openai` is the port of `protocore.providers.openai_compat`
(`spec`, `wire`, `stream`, `failures`, `tokenize`, `provider`) over `reqwest`.
`protocore.native.openai.NativeOpenAICompatibleProvider` is its Python name.
The Python provider stays as it is, and nothing replaces it: the native one is
chosen explicitly.

## What it does the same

The request body (value and key order), the headers, the SSE reading, the
deltas, the usage, the verdict of every refusal and the text of its message,
the first-byte resend, the structured-output path, the counting routes, and
what the callbacks are called with, in which order, and what their exceptions
do. `export/gate/native_provider/parity.py` runs the pinned adapter and the
native one against one fake server and compares all of it, scenario by
scenario (206 scenarios, 53 of them with callbacks).
`export/gate/native_provider/run_pin_tests.py` runs the pin's own provider
tests on it (below).

## Where the numbers come from

| What | Source |
|---|---|
| connect timeout, read timeout, first-byte timeout and resends | `EndpointSpec` (`connect_timeout_seconds`, `timeout_seconds` as a per-read bound as in `httpx`, `first_byte_timeout_seconds`, `first_byte_retries`) |
| retries, backoff, the wait of a 429, the idle watchdog | the turn, by `LoopConstants`, from the `ProviderFailure` of the error (`retryable`, `retry_after_seconds`). The provider retries nothing itself. |
| TLS roots | the system store (`rustls-platform-verifier`) plus `HttpOptions.ca_file`; with `trust_env` (the default) `SSL_CERT_FILE`, else `SSL_CERT_DIR`, replaces the system store, as it replaces `certifi`'s in `httpx` |
| proxy | `HttpOptions.proxy` for every request; else, with `trust_env`, what `httpx.AsyncClient()` picks from the environment (below) |
| body limits | `HttpOptions.max_response_bytes` (64 MiB: a whole completion or counting answer), `max_error_body_bytes` (1 MiB: the body of an HTTP 400+), `max_sse_event_bytes` (16 MiB: one event of a stream before its blank line, the unfinished line included), counted on the decoded bytes; `drain_after_done_ms` (5 s: how long the rest of a stream is read after `[DONE]` for the connection's reuse) |

## The callbacks

`image_loader`, `on_usage`, `on_failure`, `admission` and `pricing` are the
arguments of the Python adapter and are awaited where it awaits them: by the
task that awaits the provider, on the loop's thread, in that task's context
(`contextvars` included). The call itself runs on a worker, and a worker never
takes the GIL: a callback is a request to the awaiting task (the drive's
trampoline, `docs/native/bridge.md`) and no lock is held across it.

What a callback raises is decided as the adapter decides it:

| Callback | An `Exception` of it | `CancelledError` / other `BaseException` |
|---|---|---|
| `image_loader` | the image becomes a note (`it could not be loaded`), logged | passes through |
| `on_usage`, `on_failure` | logged (`the usage observer raised`, `the failure observer raised`); the call goes on | passes through |
| `admission.reserve` | `SpendRefused` is a `budget` failure and nothing is sent; any other exception propagates | passes through |
| `admission.settle`, `release` | logged; the answer (or the refusal in flight) stands | passes through |
| `pricing` | propagates (before the request when there is an admission, after it otherwise) | passes through |

A reservation is settled once or released once, on every way out: a refusal
releases it as `refused`; an error in the middle of a stream, a stream that
ends without a finish, a cancellation anywhere, and a stream closed early
release it as `interrupted`; a stream settles before the `usage` delta is
yielded. A cancellation is counted by the call and consumed at its next wait:
a request on the network is dropped (the connection closes), a callback is
cancelled and awaited to its end, and then the `finally` part runs - the
release, with its own callback - before the call ends with `CancelledError`.

`pricing` answers a `ModelPricing` (the arithmetic runs natively) or any
object with `estimate(prompt_tokens=, max_output_tokens=)` and `cost(usage)`.

## `client=`

An `httpx.AsyncClient` of the caller's. The provider sends through it as the
adapter does - `post` for a whole answer, `send(stream=True)` and
`aiter_lines()` for a stream, `aread()` of a refusal, `aclose()` of every
response - each one awaited in the task that awaits the provider, under the
first-byte deadline (`asyncio.timeout`: the client's coroutine is cancelled and
awaited, then the identical request is sent again). The client's transport,
mounts, auth and event hooks apply; it is never closed by the provider. An
`httpx.HTTPError` it raises is classified as the adapter classifies it
(timeout, `connection`, `unknown`); any other exception propagates. With a
client the provider builds no `reqwest` client, so the environment's proxy and
roots are not read.

## As a port of the engine

`NativeOpenAICompatibleProvider` is registered as a native class of
`ILLMProvider` (`export/native_classes.toml`, `compat/native.rs`): an engine
given an instance calls the crate's provider on a worker, without the GIL
(lane `native`). A subclass that overrides a port method (`complete_text`,
`stream_with_tools`, ...) has that method called on the host and the others
stay native (lane `partial`). `build_body` and `estimate_spend` are not port
methods: overriding them has no effect on the native calls. The contract's
`complete_text`, `complete_structured` and `count_request_tokens` are
coroutine functions on the Python class, as `ILLMProvider` declares them.

## The proxy

The reference builds `httpx.AsyncClient(timeout=...)`, and `trust_env` is
`httpx`'s default, so its proxy is the environment's. The native provider reads
it the same way, once, when it is built (`HttpOptions.trust_env`, on by
default; `HttpOptions.proxy` wins and then the environment is not read):

1. `urllib.request.getproxies_environment()`: every `<name>_proxy` variable in
   any case, the lowercase spelling winning, an empty lowercase one cancelling
   the uppercase one, `HTTP_PROXY` ignored when `REQUEST_METHOD` is set;
2. `httpx._utils.get_environment_proxies()`: `http`, `https` and `all` become
   `http://`, `https://` and `all://`; each entry of `no_proxy` is a pattern
   with no proxy (`*` turns every proxy off; an entry with `://` is a URL
   pattern; an IP or `localhost` matches exactly; a name matches itself and its
   subdomains, `.name` its subdomains only; a port limits the rule);
3. `httpx.URLPattern` priority: a pattern with a port first, then the longer
   host, then the longer scheme; the first that matches decides.

A proxy with a scheme `httpx` does not take (`ftp://`) is its `ValueError` at
construction. `socks5` / `socks5h` proxies are not supported (the build has no
SOCKS feature of `reqwest`); a provider built under one fails at its first
request. `crates/protocore-py/tests/test_native_provider_proxy.py` puts 23
environments against 21 URLs in front of the real `httpx` and the native
resolver and compares the decisions.

## The pin's own tests

`run_pin_tests.py` runs `tests/unit/providers/*` and
`tests/scenarios/test_openai_compat_run.py` of the pin, unchanged, on the
wheel, with `pin_plugin.py`: every provider a test builds is a
`NativeOpenAICompatibleProvider`, in two runs - over a `SocketFakeServer` (a
real socket that serves the test's own `FakeServer`: its `httpx.Response`
chunk by chunk, `ConnectError` as a closed socket, `ReadTimeout` as silence;
connections are kept alive, so the provider's pool takes them out again, and
the run fails when no request reused one - `PIN_KEEP_ALIVE=0` closes each)
and through the test's own `httpx.AsyncClient` (`client=`). Nodes that cannot
answer for the native provider are in `pin_exceptions.toml` with their
reasons, at most a tenth; nodes whose test needs another area's unbuilt port
are `blocked` and keep the check RED.

## Differences from the Python adapter

* TLS roots are the system's, not `certifi`'s; `ca_file` adds a bundle.
* `user-agent` and `accept-encoding` differ (`gzip, deflate`); they are not
  compared.
* There is no write or pool timeout (`reqwest` has none).
* A request is cancelled by dropping it: an `asyncio` cancellation of the
  awaiting task closes the connection; `aclose()` of a stream does too.
* A stream ends at `[DONE]` without waiting for the rest of the body, which
  is then read to its end on the runtime (up to 64 KiB, within the read
  timeout and `drain_after_done_ms`), so the connection goes back to the pool even when the server
  ends the body in a write of its own; `httpx` closes a connection whose body
  it had not read to the end.
* The message of a transport error follows `httpx` for the cases the parity
  golden covers (timeouts, a refused or reset connection, a body cut off).
* A stream abandoned without `aclose()` and without being read to its end
  releases its reservation when it is collected, whichever thread drops it:
  the stream remembers the host of its last call (detached) and the runtime it
  ran on, and the release is a task of the runtime. A Python `admission` is
  reached by a job of the loop's queue of that host, which starts
  `admission.release(...)` as a task of the loop (no GIL on the worker), as
  `asyncio` does with the `aclose()` of an abandoned generator. A loop that is
  gone is an error in the log, never a silent skip. The release happens once
  (`aclose()`, a settled stream and one never iterated release nothing more).
* A response is held to the body limits of `HttpOptions` (above); `httpx`
  reads a body of any size. Past a limit the call fails with an
  `LLMProviderError` (reason `server_error`, not retryable: a server that
  sent that much once sends it again) whose message names the limit, and
  the rest of the body is not read; a `Content-Length` past
  `max_response_bytes` is refused before a byte is read. A refusal (HTTP
  400+) is read to `max_error_body_bytes` and classified by its status and
  that head, so a long error page of a proxy (a 429 or a 503 in HTML) keeps
  the verdict - and the retry - its status gives it.
  `crates/protocore-py/tests/test_native_provider_limits.py` floods each
  limit with a gibibyte the server never gets to send.
* A host transport (`client=`) reads within the same limits as it reads:
  `post` is `send(stream=True)` and the body is read piece by piece, the
  line of a stream is held to `max_sse_event_bytes` while `httpx` still
  collects it, a refusal is read to its head
  (`protocore/native/openai_transport.py`, the `ReadLimits` of the
  `Transport` trait); a `gzip` or `deflate` body is inflated there from the
  raw bytes, at most 1 MiB at a time, as `httpx` inflates it (the same
  `zlib` modes; any other encoding is left to `httpx`). Before, the whole
  body was in memory before its size was looked at: a gzip body of 1 MiB
  inflating to 1 GiB grew the client's peak resident set by 2.0 GiB and
  took 4 s of CPU; now 26-29 MiB and 0.1 s, as the native client
  (`test_native_provider_gzip_bomb.py`, 10 GiB measured in the report).
* The provider has no `_client`; `aclose()` has nothing to close.

## Event loop

The client lives on the bridge's runtime. A call returns a native awaitable;
the loop's thread does no I/O and waits on nothing but the callbacks it was
asked to run.
