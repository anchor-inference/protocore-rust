# Native port: area `stream`

Streaming, recovery, resilience.

Written by this area only (`export/owners.d/stream.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

| module of the pin | crate | binding | facade |
|---|---|---|---|
| `runtime/resilience.py` | `runtime/resilience.rs` | `bind/stream/resilience.rs` | every name native |
| `runtime/llm/delta_bridge.py` | `runtime/llm/delta_bridge.rs` | `bind/stream/delta_bridge.rs` | every name native (`_FINISH_REASON` is a copied alias) |
| `runtime/query.py` (stream round, recovery, compaction round) | `runtime/query/{stream,recovery,compaction_round}.rs` | - | waits for the turn's skeleton |

### Resilience

The crate holds every decision: the marker tables, `reason_to_error_class`,
`classify_transport_error` and `transport_retry_after_seconds` over a
`FailureView` (the reading of one raised failure, in the reference's order:
`isinstance`, then the verdict, then `str(exc).lower()`), the decorrelated
jitter (the draw is the caller's `uniform(lo, hi)`), the deadline reserve,
`ResiliencePolicy::decide`, and the transport loop:
`resilient_transport_call` over a `TransportHost`, plus the pieces a host's
own driver needs (`budget_is_consultable`, `after_decision`,
`effective_max_attempts`).

The binding reads the host's objects as the reference does
(`getattr(..., None)` swallowing only `AttributeError`, `float()` swallowing
only `TypeError`/`ValueError`, truthiness) and draws the jitter from the
caller's `random.Random` or the module `random`, so a seeded run gives the
reference's numbers. `ResiliencePolicy.decide` returns the facade's
`ResilienceDecision` built with the reference's keyword arguments.

The coroutines (`resilient_transport_call`, `_maybe_rebuild_transport`, the
four methods of `TokenBucketRetryBudget`) are `NativeCoroutine`s whose body
is a `driven::Machine`: it asks for an awaitable, and `Driven` delegates to
it the way `await` does. They run in the awaiting task and suspend only
inside what the reference awaits - `transport.invoke`, the budget's methods,
`rebuild()`, `sleep` - so a cancellation lands where it lands in the
reference (no worker, no bridge). The budget's methods are `async with
lock:` with the lock's own `__aenter__`/`__aexit__` (the injected lock, or
an `asyncio.Lock`) and the bucket operation between them; the buckets are
the host's dict of `RetryBudgetState`s.

A give-up is `ToolTransportRetryBudgetExhausted` with `__cause__` and
`__context__` the failure; an exception raised while a failure is being
handled gets that failure as `__context__`, as the interpreter's implicit
chaining gives it. The two warnings (observer, rebuild) go to the module's
logger with `exc_info`.

### Delta bridge

The crate has the translation of one `LLMStreamEvent` (`provider_delta_of`,
with the names as constants and `normalise_finish_reason` over the lowered
reason) and `delta_to_turn_events` for the native turn. The binding builds
the facade's `ProviderDelta` and `TurnEvent` with the reference's keyword
arguments from the host's objects (`evt.payload or {}`,
`payload.get(key, default)`, `dict(payload)`, `str(value).lower()`), so a
value the model refuses fails with the model's error.

## Known differences

- `stream_events_to_provider_deltas(upstream)` returns a native async
  iterator (`__aiter__`, `__anext__`, `aclose`), not an async generator:
  `inspect.isasyncgen` is false and there is no `asend`/`athrow`. It takes
  `aiter(upstream)` at the first `__anext__`, where the reference's
  generator body starts; `aclose()` leaves the upstream alone, as the
  reference's `async for` does. After an error or the end, `__anext__`
  raises `StopAsyncIteration`.
- `ResiliencePolicy.decide` reads `error_class` by its value, so a plain
  string equal to a member's value decides as that member (the reference
  compares with `is` in two places and would treat such a string as a
  non-member there).
- `attempt` / `max_attempts` are taken as integers and the float knobs as
  floats; the reference would also accept other numbers.
- The `TypeError` of a non-awaitable has the interpreter's wording of the
  running version (3.14 changed it).

## Checks

- `crates/protocore/tests/stream_resilience.rs`: the transport loop over a
  scripted host (retry, give-up without a charge on the last attempt,
  structural failure, cancel during the backoff spends no token, budget
  suppression, success deposit), the classifier's reading order, the hint
  precedence; unit tests in both modules.
- `crates/protocore-py/tests/test_stream_resilience.py`: the pin's
  `resilience.py` and `delta_bridge.py`, loaded from the pinned checkout,
  against the wheel's: classification and hints of twelve failures, seeded
  decisions (40 seeds x every class x four attempts), ten transport-loop
  scenarios (value, raised class and message, `__cause__`/`__context__`,
  calls, rebuilds, sleeps, observer, budget tokens, log records), the
  injected lock's ordering, the delta stream and its turn events.

## Files

Every file this area owns matches a pattern of `export/owners.d/stream.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/stream.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/stream.toml`, `export/gate/log_messages.d/stream.toml`,
`export/gate/gate.d/stream.toml` (its checks) and `export/facade/native.d/stream.toml` (the
names the extension builds for its modules).
