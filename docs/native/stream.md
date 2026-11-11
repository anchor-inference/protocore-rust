# Native port: area `stream`

Streaming, recovery, resilience.

Written by this area only (`export/owners.d/stream.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

| module of the pin | crate | binding | facade |
|---|---|---|---|
| `runtime/resilience.py` | `runtime/resilience.rs` | `bind/stream/resilience.rs` | every name native |
| `runtime/llm/delta_bridge.py` | `runtime/llm/delta_bridge.rs` | `bind/stream/delta_bridge.rs` | every name native (`_FINISH_REASON` is a copied alias) |
| `runtime/query.py` (stream round, recovery, compaction round) | `runtime/query/{stream,recovery,compaction_round,request}.rs` | - | none: the native turn drives them (see "The stream round") |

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

### The stream round

`runtime/query/stream.rs` is `_drive_one_stream` (`query.py:4952`): one
attempt of an assistant message. `drive_one_stream` builds the request,
reads the provider's stream into a `StreamAttemptResult` (finish reason,
tool calls, text, reasoning, the provider's reasoning items, the narration
cut) and emits the frames of the round; the turn's loop decides what the
round means. The request is the system sections and the history, with these
steps in the reference's order:

- `request::repair_outbound_tool_pairing` (`query.py:13036-13176`) runs on
  every request: each kept tool call of an assistant message is followed at
  once, in call order, by a tool message holding its first real result found
  anywhere in the list, or by an `is_error` result carrying the
  `tool_result_pairing_repair` prompt text; a result block elsewhere is
  dropped (a message it leaves empty with it); only the first occurrence of a
  call id is kept. Messages the repair does not rebuild are the list's own
  `Arc`s.
- cache breakpoints by `apply_system_and_3`, the observability context, the
  request manifest (`manifest_request`, with the `provider_rung`,
  `request_manifest_id` and tool-surface digest of the step settings) and the
  `tool_surface_advertised` event;
- the output cap: the budget's ratio, then the smaller cap a bounded
  context-overflow recovery asked for
  (`_apply_context_overflow_retry_output_cap`), and the hard fit of the
  request into the window; a request the local fit refuses is an
  `LLMContextWindowExceeded`, which goes the reactive way, not an
  `Unbuilt`.

The stream carries every kind of delta the reference reads: text, thinking
(a collapsed block, a change of block kind, `content_block_stop` as an empty
text delta), and tool-use start / input / stop with the withheld calls of a
forced terminal turn, the visibility rules, the split of the narration from
the answer and the suppression of meta text. A reasoning item of the provider
is kept on the result and reaches the next request. The stop flag is read before
each delta is acted on (`query.py:5436`).

### Idle watchdog

`IdleWatchdog` is `_iter_with_idle_watchdog` (`query.py:6170`), and
`next_watched_delta` reads one delta under it. The budget of the next wait is
one of three windows: `first_token` (the larger of the request's first-delta
budget and the idle timeout, until the first delta that is not progress;
`first_delta_budget` gives one only for a request that asked for thinking),
`reasoning` (while thinking deltas flow) and `baseline`. Items that are not
deltas (`message_start`, `content_block_start`, unknown events, items of the
stream's other kind) are read inside the same wait; they neither reset nor
extend it. A budget that is infinite waits without end; zero or less times
out at once. Every delta is handed to `observe` before it is acted on: it
logs the stall warning and the reasoning-window open / close lines under
`protocore.runtime.query` and moves the windows. A wait that runs out ends
the stream with `idle_error`: an `LLMStreamIdleError` classified `timeout`
and retryable, raised where the provider's own failure would be, so the
recovery loop below answers it as it answers the reference's. A
cancellation of the drive during the wait is `TurnError::Cancelled`. The
deep strategy's plan call reads under the same watchdog. The contract for a
caller that reads a provider stream of its own is the doc comment of
`IdleWatchdog`.

### Pending tool-call names

`PendingToolCallNames` is the engine slot of `_pending_tool_call_names`
(`query_engine.py:1280`; not in `_REARM_PRESERVED_ATTRS`): the name each
streamed call announced at its start, by call id, for the stop that closes it.
`remember_tool_name(engine, id, name)` stores it, `tool_name_for(engine, id)`
answers `""` for an unknown id, `forget_tool_name(engine, id)` drops it
(`query_engine.py:2814-2820`). The stream round writes the name at
`tool_use_start` and reads it for the stop that closes the call; the serial
tool round (`dispatch/serial.rs`) reads it for the name of a call and
forgets it when the call settles, and the truncated-call policy forgets it
through `TurnState::forget_tool_name`.

### Recovery

`runtime/query/recovery.rs` holds the in-place recoveries the loop calls
where the reference calls them, and the primitives the core's turn policies
are built from, one factory per primitive:

- the partial of a failed attempt into the transcript
  (`persist_partial_attempt_to_history`, marked
  `PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY`): its text and every completed
  call as a `ToolUseBlock` (`query.py:3349-3356`), and
  `rebuild_context_for_recovery` for every restart. The same write is the
  `record_partial_attempt` callback a policy gets at `output_truncated` and
  `empty_model_turn` (`partial_recorder`). A native `TurnCallback` returns
  nothing, so a refusal of the write (an `Unbuilt` narration split, say) is
  kept in the callback's `PartialRefusal` and raised by the loop as soon as
  the consultation returns; it wins over the policy's outcome. Deviation: in
  the reference the exception leaves the policy at the call, so a Python
  policy that catches it could go on; here the policy finishes first and
  the turn then fails with the refusal;
- the provider chain: `reason_permits_provider_advance` (a rate limit or a
  timeout is its own answer; any other failure advances only on a verdict
  whose reason, compared by value, is one of `PROVIDER_ADVANCE_REASONS`),
  `advance_provider_chain` over `QueryEngine::replace_llm`,
  `policy_fallback_event`, `model_changed_event`, `current_chain_rung`;
- transient retry: `transient_retry_permitted` (no stop flag, deadline not
  reached), `draw_transient_retry` on the recovery budget,
  `transient_retry_backoff_seconds` (`base * 2 ** (attempt - 1)`, the
  verdict's `Retry-After` when it is longer, both clamped by the ceiling) and
  `await_transient_retry_backoff` on the engine's timer, with the
  `policy_transient_retry_event`;
- empty and cut rounds: `charge_empty_round`, the thinking-continue prompt
  and event, and the reasoning-after-cut recovery
  (`step_reasoning_after_cut`, `restore_reasoning_after_cut`, the nudge and
  its event). The temporary thinking / effort controls it sets are the engine
  slot `ReasoningRecovery`: they come before the live and configured controls
  while set, `clear_reasoning_recovery_overrides` and
  `reset_reasoning_recovery` drop them (the latter also restarts the retry
  budget), a re-arm clears them, and a resume restores them from the snapshot;
- context overflow: `compaction_round::handle_context_window_exceeded`
  (`query.py:5956-6152`), one reactive compaction and bounded, strictly
  smaller output caps, calibrating from the provider's rejection;
- `output_cap_policy`: `OutputCapRecoveryPolicy` of the core set. A round cut
  in prose is resumed on `max_output_recovery_count` and, past the bound,
  winds down or ends on `output_length_exhausted`. A round cut mid-call is
  refused loudly: the salvage, dispatch and park callbacks are dispatch's
  and say `Unbuilt` (see below).

### Compaction round

`runtime/query/compaction_round.rs`: `run_compaction` is `_run_compaction`
(`query.py:2856`) over the engine's context manager: idle probe, suspension
of the turn's lifecycle hooks, the manifest of the summariser's requests,
unload of the tools the pass drops. A token-estimate factor the pass learns from a usage or a refusal is
bound on the native config at once and reaches the host's own config object
through `EngineHost::calibration_changed` (called only when the factor moved),
so the next turn, which reads the host's config again, starts from it. The
latches (`compaction_attempted_for_current_turn`, its reactive sibling and the
overflow state) are fields of `EngineState` and are reset by
`reset_recovery_state`.

### What is refused loudly

Each of these is `TurnError::Unbuilt` (a stub for the gate), never another
answer:

- the loop guard (`rc.loop_guard_enabled`; `stream.rs`
  `drive_one_stream`) and `strip_stream_repeat`;
- a narration prefix in `split_answer_text_blocks`, and a persisted partial
  attempt with completed tool calls;
- a non-leading system message in the history
  (`_normalize_outbound_system_messages`, the context area's);
- a `turn_context_provider` (`_with_turn_context`);
- the forced-tool slot of a request with tools when a run-level
  precondition, a forced terminal call, the convergence driver's tool or the
  read-back gate would claim it;
- a round that stopped with any finish other than `stop`, `tool_use` or
  `length` (the refusal policy's);
- `manual_compact_checkpoint` and `calibrate_near_compaction_trigger` over a
  provider that counts requests;
- the callbacks of the output-cap policy for a round cut mid-call
  (`_truncated_call_state_path`, `_salvage_truncated_write_to_disk`,
  `_build_truncation_chunk_recovery_text`, `_is_content_mutation_truncation`,
  `_truncated_call_paths`, `_longfile.is_enabled`,
  `_run_chunkable_write_names`, the longfile notes, `_dispatch_tool` of the cut
  call, `_park_pause_interrupt`, `_interrupt_parked_event`,
  `_history_tool_result_is_terminal`, `_policy_pair_orphan_tool_calls`).
  `salvage.partial_content` returns `""` because its signature carries no
  error, but the policy reaches it only after `driver_enabled`, which refuses.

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
- `crates/protocore/tests/stream_recovery.rs` (the recovery primitives
  against the pin), `stream_reasoning_recovery.rs`,
  `stream_output_cap.rs`, `stream_context_overflow.rs`,
  `stream_compaction_round.rs`, `stream_manifest.rs`: the rounds with a
  scripted provider.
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
