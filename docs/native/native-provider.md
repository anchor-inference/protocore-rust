# Native OpenAI-compatible provider

`crates/protocore-openai` is the port of `protocore.providers.openai_compat`
(`spec`, `wire`, `stream`, `failures`, `tokenize`, `provider`) over `reqwest`.
`protocore.native.openai.NativeOpenAICompatibleProvider` is its Python name.
The Python provider stays as it is, and nothing replaces it: the native one is
chosen explicitly.

## What it does the same

The request body (value and key order), the headers, the SSE reading, the
deltas, the usage, the verdict of every refusal and the text of its message,
the first-byte resend, the structured-output path and the counting routes.
`export/gate/native_provider/parity.py` runs the pinned adapter and the native
one against one fake server and compares all of it, scenario by scenario.

## Where the numbers come from

| What | Source |
|---|---|
| connect timeout, read timeout, first-byte timeout and resends | `EndpointSpec` (`connect_timeout_seconds`, `timeout_seconds` as a per-read bound as in `httpx`, `first_byte_timeout_seconds`, `first_byte_retries`) |
| retries, backoff, the wait of a 429, the idle watchdog | the turn, by `LoopConstants`, from the `ProviderFailure` of the error (`retryable`, `retry_after_seconds`). The provider retries nothing itself. |
| TLS roots | the system store (`rustls-platform-verifier`) plus `HttpOptions.ca_file` |

## Differences from the Python adapter

* TLS roots are the system's, not `certifi`'s; `ca_file` adds a bundle.
* `user-agent` and `accept-encoding` differ (`gzip, deflate`); they are not
  compared.
* Python callbacks (`image_loader`, `on_usage`, `on_failure`, `admission`,
  `pricing`) and `client=` are not taken by the Python class; the Rust API
  takes `ProviderOptions` with the same callbacks as Rust closures.
* There is no write or pool timeout (`reqwest` has none).
* A request is cancelled by dropping it: an `asyncio` cancellation of the
  awaiting task closes the connection; `aclose()` of a stream does too.
* The message of a transport error follows `httpx` for the cases the parity
  golden covers (timeouts, a refused or reset connection, a body cut off).

## Event loop

The client lives on the bridge's runtime. A call returns a native awaitable;
the loop's thread does no I/O and waits on nothing.
