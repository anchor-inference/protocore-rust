# Native port: area `stream`

Streaming, recovery, resilience.

Written by this area only (`export/owners.d/stream.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

| module of the pin | crate | binding | facade |
|---|---|---|---|
| `runtime/resilience.py` | `runtime/resilience.rs` | `bind/stream/resilience.rs` | every name native |
| `runtime/llm/delta_bridge.py` | `runtime/llm/delta_bridge.rs` | `bind/stream/delta_bridge.rs` | every name native (`_FINISH_REASON` is a copied alias) |
| `runtime/tool_call_ids.py` | `runtime/tool_call_ids.rs` | `bind/stream/tool_call_ids.rs` | every name native |
| `runtime/query.py` (stream round, recovery, compaction round) | `runtime/query/{stream,recovery,compaction_round,request}.rs` | - | none: the native turn drives them (see "The stream round") |

### Tool call ids

Every call of a response is given an id of its own in the conversation as
the response arrives, before any event, history entry, dispatch or approval
reads it (`delta = call_ids.assign(delta)` of `_drive_one_stream`). The
engine keeps the ids it has used in `EngineState::tool_call_ids_used`
(`_tool_call_ids_used`): every request adds the ids of the history and of
the outbound list, a re-arm keeps them, a snapshot does not carry them, and
a host adds the ones from before the history with
`QueryEngine.reserve_tool_call_ids`. A repeat takes the next number of its
stem (the number unbounded and read in any script, as `int()` reads `\d+`)
or a `_2` suffix. The outbound pairing repair first rekeys a stored repeat
(`rekey_repeated_tool_call_ids`), which leaves a list without one as it is.
The binding's `ToolCallIdAssigner` extends the caller's own set in place and
answers the caller's delta where it renames nothing.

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
- the output cap (`query.py:4975-5002`): the budget's ratio; less the
  run's adaptive safety band (`resolve_safety_band_value`, the host's band
  asked for `current()` through the drive, 0 with the kill-switch off, with
  no band or when it raises an `Exception`); floored on the forced-final
  turn by `terminal_synthesis_output_reserve_tokens`, never above the
  ratio's cap (`apply_terminal_synthesis_output_reserve`); then the smaller
  cap a bounded context-overflow recovery asked for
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

### The cuts of a stream

`drive_one_stream` reads the stream through two watches (`StreamCallWatch`, `ReasoningOnlyWatch`,
`query.py:6091`, `:6356`), each stopping it where the pin does and nowhere else; the final answer is
read and shown as it arrives, nothing holds it back.

- The tool-call watch exists when `stream_tool_call_cut_enabled` is on, the message does not inherit
  another's count and `stream_call_room` finds a bound (`max_tool_calls_per_turn` less what the message
  was admitted for, the run's tool-call budget; none while a wind-down is in force). The request carries
  the room as `close_finished_tool_calls_after`. `pass` holds the frames of a call that starts once the
  room and one more have started and lets them through whole when their stop arrives before the cut;
  after the cut only what the stream has finished (`finishing`) is read, and an error of the stream
  after the cut ends the read (the calls kept are whole). `completed` counts a call that is whole
  (neither `truncated_by_output_cap` nor `args_partial_truncated`) and cuts after the one past the room.
- The reasoning-only watch exists when the ratio is set, the run is not in deep mode, the request asks for
  thinking, no terminal call is being forced and the reasoning-only recovery would retry the cut
  (`reasoning_cut_retries`). It estimates the reasoning read only once enough characters have arrived
  to reach the limit at the densest ratio; the delta that reaches the limit is read into the message and
  the stream stops at the next reasoning delta, unless an answer, a call or a delta with `answer_follows`
  came first.
- A cut stream is closed through `PortStream::aclose_cut` with a `StreamCutNotice` (the finish the loop
  gives the message), the usage of the cut is the provider's (when it settled) or the run's estimate
  (`charge_cut_stream_usage`, logged as `query.<kind>.estimated_usage`), and the attempt carries
  `stream_cut` and `stream_cut_reason` to `response_received`, `turn_end`, the `message_stop` of a message
  that made calls and the `TurnContext` of the empty-turn seam.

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

`_iter_with_idle_watchdog(source, ...)` of the module is that watchdog over a
host's async iterator: each wait is the loop's
`asyncio.wait_for(iterator.__anext__(), timeout=...)`, as in the reference,
and every decision (budget and window, the stall and window warnings, the
idle error with its `classified` verdict) is the crate's `IdleWatchdog`,
asked by a few lines of Python glue (`bind/stream/watchdog.rs`). The budgets
are the caller's (`IdleWatchdog::with_budgets`; without a reasoning budget a
thinking delta opens no window). The warnings, written under the watchdog's
lock, are flushed to `logging` before the delta is handed on.

The upstream liveness scenario (`test_stream_liveness.py`) runs the turn on
`tests/_fixtures/virtual_clock.py`, whose selector jumps the clock to the
next timer whenever no descriptor is ready. On the default path the consumer
polls the native turn in its own step, and the scenario passes as it does on
the reference. A turn polled by the runtime only (a history past
`PROTOCORE_RT_INLINE_MAX_HISTORY`) reads the provider on a worker and wakes
the loop through its self-pipe; between the two that selector sees nothing
ready and jumps the 90 s idle timer. That path's property is asserted on
tokio's paused clock by `crates/protocore/tests/stream_liveness.rs`; the
scenario carries no native exception.

### Driven by hand

The pin's tests drive one attempt without a turn: `_rebuild_context_for_recovery(engine)`
(a coroutine; its value is the crate's `RoundContext`, opaque), a
`ContextBundle` the host built with `context_manager.build_context` (its
messages, tools and sections, estimated as the turn does),
`_StreamAttemptResult()` (the crate's accumulator, in one place: the drive
changes it on every delta, so the host reads the result so far between
events) and
`_drive_one_stream(engine, context, result)`, an async generator over the
crate's attempt. `_emit_llm_terminal(engine, exc, kind=...)` is an async
generator over the crate's terminal. `_calibrate_token_estimate`,
`build_llm_request`, `run_has_final_answer`,
`_transient_retry_backoff_seconds`, `_first_delta_budget` and
`_step_reasoning_after_cut` are the crate's functions. The engine's
`set_token_estimate_calibration`, `reset_recovery_state`,
`prompt_tokens_now`, `needs_compaction` and `recovery_budget` are methods of
the native engine object; the counters the turn keeps
(`last_observed_prompt_tokens`, the no-gain backoff, the calibration's model
and baseline, `_exact_count_model`, `_reasoning_length_cut_count`,
`_transient_stream_retry_count`) are slots over the engine's state
(`bind/stream/engine_methods.rs`).

### The recovery budget

`RunScopedData.recovery_budget` is where the budget lives
(`RecoveryBudgetState`): `permits`, `draw`, `settle`, the values a snapshot
and `recoverable_after` read. A budget nobody handed the engine is the
crate's (`NativeRecoveryBudget`) and costs a turn no call into Python. A
budget on the host's run state (its field, its setter, `rearm(recovery_budget=)`,
a restored snapshot) is the only copy: every operation reads the field and
calls the object's own method, through the drive's `inline_blocking` (off a
drive, with the GIL here). The first host read of `run_state.recovery_budget`
or `engine.recovery_budget` turns the crate's budget into the host's object,
with what the turn drew: the crate's budget hands itself over under its own
lock (`RecoveryBudgetState::hand_over`), so a draw the turn makes on a worker
meanwhile is either in the values or made on the host's object. `repr`, `==`
and `__reduce__` of the run state read the field through the same getter.
What the host's object raises is the operation's error and leaves the turn,
the snapshot or the resume, as the method's exception leaves the
reference's. `settle` runs once per answered round (`query.py:3917`), never
per delta.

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
  `empty_model_turn` (`partial_recorder`). A `TurnCallback` returns a
  `Result`, and what a host's callback (`_turn_at(record_partial_attempt=...)`)
  raises leaves the policy at the call, as in the reference. The loop's own
  write, when refused (an `Unbuilt` narration split, say), is the
  callback's error: the `TurnError` travels inside the `PortError`
  (`From<TurnError> for PortError` carries it) and leaves the policy at the
  call, as the reference's exception does; a policy that raises it on ends
  the turn with the loop's own error, one that catches it goes on
  (`stream_partial_attempt.rs`);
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
- `manual_compact_checkpoint`, and over a provider that counts requests
  both `calibrate_near_compaction_trigger` and the exact count of
  `fit_request_to_context_measured` for a request whose estimate is within
  the margin of the clip limit (`drive_one_stream`) (the run's exact-count cache is shared state
  under a lock and cannot be held across the count's await; the module's
  `_calibrate_near_compaction_trigger` is not bound for the same reason);
- the synthetic write that lands a cut write's partial body
  (`_salvage_truncated_write_to_disk`, the terminal area's); the finished
  siblings of a cut message run through the round's own dispatch, park and
  orphan pairing (`dispatch::sibling_primitives`), and the cancel checkpoint
  before each salvage write is honoured
  (`crates/protocore/tests/stream_salvage_cancel.rs`).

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
