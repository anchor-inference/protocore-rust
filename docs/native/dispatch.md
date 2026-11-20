# Native port: area `dispatch`

Tool dispatch, permissions, preconditions, intent and outcomes.

Written by this area only (`export/owners.d/dispatch.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Built and answering the pin:

- **Permission gate** (`crates/protocore/src/runtime/tool_permission.rs`). Every
  stage of `ToolPermissionGate.check` is a function of the crate: the whitelist
  (`whitelist_stage` / `whitelist_with`: blocked, the visible set with pinned and
  forced-pinned, the never-delegated refusal of a child run, the subagent
  narrowing), the classification (`classify_with`), the shell, host-allowlist and
  path policies at the level of the text they read (`decide_with`, `decide_host`,
  `decide_path`), the hook projection (`project_hook_facts` /
  `project_hook_result`), the fail-closed decision of a raising hook
  (`hook_failed`) and the settlement (`settle_hook_decision`: a satisfied pre-tool
  approval, a covering session grant). The three policies implement the
  `IToolSafetyPolicy` port; `ToolPermissionGate::check` runs the stages over the
  ports and `ToolPermissionGate::for_ports` builds the dispatcher's gate from
  `Ports.tool_safety_policies` / `tool_safety_policies_default` (`None` = the
  defaults, an empty sequence = none). `ToolPermissionDecision` is the port
  contract's type (it replaced the stand-in in `ports/contract.rs`).
- **URL hosts** (`url_hostname`): `urlparse(url).hostname` as Python 3.12–3.14
  compute it for an ASCII network location without brackets (leading C0/space
  stripped, tab/CR/LF removed, scheme split by `scheme_chars`, netloc up to `/?#`,
  user info dropped, port cut, the part before `%` lowercased); an unbalanced
  bracket is the reference's `ValueError("Invalid IPv6 URL")`. A bracketed or
  non-ASCII network location is `UrlHost::Deferred`: it needs the interpreter's
  `ipaddress` and NFKC tables, so the caller reads it (the binding asks
  `urllib.parse.urlparse`; the crate without a `host_reader` raises a
  `ValueError` naming the URL rather than answer differently).
- **Session grants** (`runtime/permission_widen.rs`): `has_metachar_or_env`,
  `preview_widen`, `grant_covers` (a `multiplexer_verb` grant whose value has
  fewer than two words raises the reference's `IndexError` exactly where the
  short-circuit reaches the index), `apply_widen`, with Python's whitespace
  (`text_analysis::pystr`).
- **Child capabilities** (`runtime/child_capabilities.rs`):
  `narrow_child_capabilities` / `narrow_declared`, `stricter_permission_mode`.
- **Binding** (`crates/protocore-py/src/bind/dispatch/`): all names of
  `runtime.tool_permission`, `runtime.permission_widen`,
  `runtime.child_capabilities`. The host's objects are read as the reference
  reads them (the tool's `name` and `side_effect_class`, the visibility sets, the
  arguments through the facade's `tool_arguments` readers, `roles_of` /
  `names_with` of a host's own role map), and every call the reference makes on a
  host object is made on it: a policy's `applies_to` / `evaluate`, the shell
  policy object's `evaluate`, the hook manager's `invoke`, and the gate's own
  `classify` / `_project_hook_result` / `_default_policies`, so a subclass's
  override is the one called. `check` is a native coroutine
  (`bind::adapters::then`): nothing runs before the first `send`, the hook's
  awaitable is awaited in the caller's task, an `Exception` from it (raised by the
  call or by the await) is logged through `_logger.warning(..., exc_info=exc)` and
  denies, anything else propagates. `_warn_once` keeps its keys in the module's
  `_warned_undeclared_slots` set. The frozen dataclasses are native
  (`native_dataclass!`); `HttpDnsAllowlistPolicy` uses `post_init_dataclass!`
  (`bind/dispatch/post_init.rs`), which runs the reference's `__post_init__`
  (both host sets lowercased with `str.lower`).

- **Outcome store** (`runtime/tool_outcomes.rs`): `OutcomeBook` (the
  dict of `InMemoryToolOutcomeStore._records` over any record type: a
  finished record is never overwritten, the first finish wins, insertion
  order kept), `InMemoryToolOutcomeStore` (the `ToolOutcomeStore` port),
  `new_invocation_id`, `unanswered_tool_use_positions` /
  `unanswered_tool_uses`, `result_position` /
  `place_result_in_source_order` over any `PairingView`.
- **Durable intent** (`runtime/intent.rs`): `IntentRecord` and its
  lifecycle (`mark_*`, `settle_*`), the fingerprint (`json.dumps(...,
  ensure_ascii=False, sort_keys=True)` of the arguments, SHA-256, 32 hex
  digits), `replay_policy_for`, `repeat_is_safe_for`, `commit_intent`,
  `intent_from_dict` over an `IntentSource`, `assert_pause_matches`,
  `find_intent`, `orphaned_intents`, `should_dispatch`. The run's records
  are `EngineState.open_intents` (a re-arm keeps them), written by the
  snapshot (`to_dict`) and read back by a resume (`from_dict`).
- **Tool preconditions** (`runtime/tool_preconditions.rs`): the
  resolution of `{param}` placeholders (`\w` as `re` reads it, path
  fields normalised), the check, the satisfaction entries, the masking,
  `derive_satisfied_from_messages`.
- **Run tool preconditions** (`runtime/run_tool_preconditions.rs`): the
  progress rules over `RunPreconditionState`, the engine's slot (a re-arm
  clears it, as the pin's attributes are not preserved); the snapshot
  writes it and a resume reads it back.
- **Turn seams** (`query/dispatch.rs`): `replay_recorded_tool_outcomes`
  and `discard_answered_tool_outcomes` with a store (`query.py:11349`,
  `:11433`).
- **Binding** of the four modules (`bind/dispatch/{outcomes,intent,
  preconditions,run_preconditions,common}.rs`). The store keeps the host's
  record objects and copies them with `model_copy`; `IntentRecord` is the
  mutable slotted dataclass over Python fields (the crate decides the
  transitions and writes back only what changed); a fingerprint's payload
  is the interpreter's own `json.dumps(..., default=str)` (with `repr` when
  it raises), so any Python value digests as in the pin. The precondition
  functions read a host's engine through its attributes; on the native
  engine the four `_tool_precondition_*` attributes are slots over the
  crate's state.

Checks: `crates/protocore-py/tests/test_dispatch_permission.py` loads the pin's
`tool_permission.py` and `permission_widen.py` and runs them beside the wheel's over
the same contracts: 9 702 gate decisions (two role maps, seven tools, 21 argument
sets with 13 URLs, three visibility policies, whitelist / child run / seven hook
answers / approval skip) compared on outcome, reason, stage, input copy, token and
the hook calls; grants and widening over 24 commands × 9 grants with the
exceptions. `test_dispatch_child.py` compares 1 152 narrowings. Crate unit tests
in the three modules.

## The tool round

- **One call** (`crates/protocore/src/runtime/tool_dispatch/dispatcher.rs`).
  `ToolDispatcher::dispatch` is `ToolDispatcher.dispatch` over the crate's
  ports: registry lookup (the `<x>_contract` hint, the unknown tool's nearest
  admitted names by `difflib.get_close_matches` in `near_names.rs`), the
  nesting ceiling, the unseen-schema line, the permission gate (the tool's
  `side_effect_class` read off the `Tool` port and passed through
  `CheckArgs`), the declared preconditions, the invocation under
  `exec::timeout` with the deferring tool's own budget, the error streaks
  (consecutive, transport-down, schema), the post_tool_use hook on every
  result, the replay metadata, the untrusted mark and the inline images
  moved to the blob store. The events are collected into the caller's list
  (every serial caller of the pin buffers them until the outcome).
- **A dispatcher of the host** (`tool_dispatch/host.rs`,
  `protocore-py/src/bind/dispatch/host_dispatcher.rs`). A `ToolDispatcher`
  the host put at `engine._tool_dispatcher` is the engine's
  `Ports::tool_dispatcher`, made when the attribute is assigned. The serial
  dispatch and the deferred drain then make one call into the host: a
  coroutine of the extension's that runs `async for item in
  dispatcher.dispatch(...)` with the pin's keyword arguments (the effective
  policy, `admit_evidence` over `engine.append_tool_evidence`,
  `lifecycle` when the registry is live) and stops at the outcome.
  `on_dispatch_start` is a callable whose awaitable runs the crate's step
  (`_mark_in_flight` of the drain, `_durable_dispatch_start` of the serial
  path) on a drive of its own in the task of the host's code that awaits it.
  The replay's consecutive-error cap stays the crate's, with the object's
  `_roles` and `_resilience_classifier` as the object answers them at each
  application, as the pin's `_ensure_tool_dispatcher(engine)._apply_consecutive_error_cap`
  reads them: `HostToolDispatcher::settle` reads the object again only when
  its type (or a base) or its instance `__dict__` changed since the last
  read, which the interpreter's type and dictionary watchers tell
  (`host_dispatcher/watch.rs`, one atomic load when nothing changed). The
  interpreter calls a type's watchers only while the type holds a version
  tag, and from 3.13 a class has at most 1000 of them: a type left without
  one after a read (a class changed more than a thousand times) has its
  object read at every application. An
  `_apply_consecutive_error_cap` or `_error_signature` defined on the
  object or a class of its MRO is refused at the assignment, or - defined
  later - at the next application. A generator that ends without a `DispatchOutcome` is
  `UnbuiltError`.
- **The round** (`query/dispatch.rs`, `query/dispatch/serial.rs`).
  `dispatch_tool_calls` is the inline block of
  `_stream_one_assistant_message` (`query.py:4151-4797`): the per-message
  cap and the rules-first holds answered without running, the pre_tool_use
  hook predicate (`_hook_matchers_could_match_tool`), the parallel
  partition, the serial walk with its cancel checkpoints and the stop that
  releases what the walk parked. `dispatch_tool` is `_dispatch_tool`: the
  wind-down's terminal-only block, the durable intent (committed, made
  durable at the tool's door for a non-repeatable tool, settled and
  forgotten), the dispatcher, `_admit_fresh_result` (entry cap, untrusted
  fence), the web-mode approval downgrade, the surface observation, the
  pending reads, the long-file driver and the run's preconditions, the
  history, the circuit breaker, the snapshot. `RoundSink` parks the first
  `tool_call_pending` (`mark_pending_approval`, snapshot, then the
  envelope); `interrupt_parked_event` announces the open set.
  `settle_interrupted_tool_intents` drops the records history answers and
  settles an orphaned dispatched one as an unknown outcome.
- The round's per-message ids and the breaker's streak, its notified set and
  the chunked-write paths live in the engine slot `RoundState`
  (`snapshot_fields()` names the two snapshot keys).

- **Delegation** (`query/dispatch/delegation.rs`). The delegation contract
  of the registered tool (`_delegation_tool`, `_delegation_child_run_count`,
  `_delegation_is_background`), the tree's cumulative ledger
  (`_resolve_run_work_ledger`: the run state's `SharedRunWorkLedger`), the
  refusal before anything is spent and its text (exhausted / short), the
  charge once every seam has let the call past, keyed on the call id, and
  this run's tree permit (`RunScopedData::subagent_tree_permit_native`,
  derived from the host's `SubagentTreePermit` at pull): its slot is given
  back across the join on a foreground child and taken again after,
  cancellably. A host permit the crate cannot drive is `Unbuilt`, never read
  as no permit.
- **Fan-out** (`query/dispatch/fanout.rs`). Two or more adjacent
  concurrent-safe calls, and two or more adjacent delegation calls when
  `max_concurrent_subagents >= 2`, run together (`exec::join::gather`, one
  forked call context per branch): the batch's intents made durable in one
  snapshot, `_drain_dispatch_tool_deferred` per call, the transcript-order
  state put back and replayed in the order the model asked
  (`_replay_dispatch_state`), a held call parked (`park_deferred_hold`), the
  wind-down's synthetic answer kept as it is, nothing placed after a call
  that ended the turn. A delegation child takes the group's width first,
  then one tree slot on a permit of its own, handed to the host's tool as a
  `SubagentTreePermit` over the same shared permit
  (`compat/convert.rs`); a child that raised an `Exception` answers with its
  own error result. Every snapshot inside a batch writes the crate's handle
  to the host's run state first (the snapshot reads the host's object).
- **Pairing repairs as Python names** (`bind/dispatch/pairing.rs`):
  `_repair_outbound_tool_pairing` (the caller's own objects where the repair
  kept a message) and `_synthesize_missing_tool_results` (the crate's plan,
  `query::dispatch::missing_tool_results`, the list rebuilt in place).

Tests: `crates/protocore/tests/dispatch_tool_round.rs` drives native turns
with a native tool (a call runs once, a misspelt name, the per-message cap,
a fanned-out batch placed in the order asked);
`crates/protocore/tests/dispatch_delegation.rs` the serial charge, the
exhausted and short refusals, the permit across the join, a background call
keeping its slot, a foreign permit refused loudly, a fanned-out pair charged
and two delegations of one message overlapping.

## Built since 2.0.0a26 was pinned

- **Query helpers over the reference's duck-typed engine**
  (`bind/dispatch/history_calls.rs`, `parked_call.rs`): `_tool_name_for_call_id`,
  `_history_has_tool_result`, `_history_tool_result_is_terminal`,
  `_tool_call_from_history`, `_apply_updated_input` (on the native engine the
  corrected fingerprint goes into the crate's open intents), `_parsed_arguments`,
  `_assert_history_has_matching_pending_tool_use`.
- **Engine coroutines and calls** (`engine_calls.rs`, `deferred.rs`,
  `round_guards.rs`, `semaphore.rs`): `_discard_answered_tool_outcomes`,
  `_apply_deferred_tool_history`, `_block_identical_tools` (one call at a
  time, the caller's call objects handed back), `_unload_tools_over_cap`,
  `_dispatch_subagent_under_semaphore` (a coroutine of the extension's
  helpers: the caller's semaphore, a slot of the native budget, the drain
  with that permit). `_drain_dispatch_tool_deferred` takes the native
  `SubagentTreePermit`.
- **Soft cap** (`query/dispatch/soft_cap.rs`): the per-tool cap of a
  subagent run counts under the run state's own lock and annotates the
  result, its metadata and the `tool_result` event; the counts and warnings
  reach the host's `ToolCallSoftCapState` in place.
- **Gated candidate delivery** (`query/dispatch/public_delivery.rs`): the
  reader envelope is an engine slot (not preserved by a re-arm).
- **Ask-user pause**: the intent goes to paused with the question's
  fingerprint, a question interrupt is parked, nothing reaches history.
- **External-call pause** (2.0.0b1): a tool that raises
  `ExternalCallPauseRequested` is announced with a `tool_call_pending`
  envelope tagged `external_call` (its `payload` read off the host's
  exception, `dict(pause.payload)`, by the installed `RaisedReader`); the
  serial dispatch marks the intent `PAUSED_EXTERNAL`, parks an
  `external_call` interrupt carrying the tool's payload and writes nothing to
  history; a fanned-out call or a delegated child parks the same way while
  its siblings keep their results, and its record stays `PAUSED_EXTERNAL`
  instead of being recorded as finished. The result cap and the untrusted
  fence leave such an outcome alone. `redispatch_external_calls` (area
  `resume`) hands every parked external call over again through
  `_dispatch_tool_preapproved`.
- **Evidence**: the producer binding is frozen in the call's context;
  records are stamped and admitted through the serial dispatch's
  `append_tool_evidence`, or deferred to the fan-out replay
  (`ingest_tool_evidence`), which admits them in the model's order before
  any other state sees the success.
- **Lifecycle**: `pre_tool_use` (deny / fail_run stop, require_approval
  parks) and `post_tool_use` fire through live registrations; the tool runs
  inside the `tool_execute` around-chain; the run state's
  `IRunToolErrorCounter` is counted.

- **Private names of `runtime.tool_dispatch`** (`bind/dispatch/private_names.rs`):
  the ten normalisation patterns are `re.compile` of the crate's own
  `MODULE_PATTERNS` (the text the dispatch matches with); `_ARGUMENT_ERRORS`,
  `_logger`; the helpers call the crate where the answer is its decision
  (`_invoke_tool_raced_with_cancel` is the crate's
  `invoke_tool_raced_with_cancel` driven on the host's loop,
  `_record_tool_call_soft_cap_warning` counts on the native run state,
  `_append_soft_cap_warning_to_content`, `_annotate_tool_result_event`,
  `_contract_hallucination_hint`, the constants' fallbacks, the line of an
  unseen tool) and read the host's own objects otherwise (a context's
  attributes, a metadata bag, the dict a replay is recorded in), so what the
  host put in a bag stays the object it put there. Pin parity:
  `crates/protocore-py/tests/test_dispatch_private_names.py` (pin and wheel
  asked the same 239 questions, also for the `query_engine` and
  `contracts.types` names below).
- **Private names of `runtime.query_engine`** (`engine/private_names.rs`):
  `PromptAnchor` and `_RunContinuity` are frozen dataclasses a host can
  subclass with an `__init__` of its own (`types/dataclass/open.rs`);
  `_REQUIRED_CONTINUITY_FIELDS` and `_READER_TURN_INTERIOR_EVENT_TYPES` are the
  crate's vocabularies; the snapshot readers build the facade's records.
- **Private names of `contracts.types`** (`types/contracts/types.rs`):
  `_reject_non_finite_floats` / `_scan_for_non_finite` are the walk the models'
  own validators use, `_cap_tool_images` the crate's cap,
  `_ORIGIN_BY_RECOVERY_KIND` / `_ORIGIN_VALUES` the crate's table.

## Where it stops

- `TurnError::Unbuilt` (area `dispatch`): a host tree permit that is not
  the crate's; a run-work ledger or tree budget on the run state that is not
  the crate's; an ask-user pause inside a fanned-out batch;
  a terminal call while the prose gate,
  the candidate repair or the pre-dispatch verify is on; a tool raced
  against the run's cancel event; rule activation with discovery on;
  `admit_evidence` handed to a host's
  `ToolDispatcher.dispatch` (a synchronous Python callable the dispatch
  takes no GIL for).
- Area `policies`: `commit_usage` with the usage ledger,
  `persist_correctness` with a writer, recovery spans of a settled intent
  with `intent_settlement_enabled`.
- A host's tool is handed the facade's `ToolContext`
  (`compat/convert.rs`): its `run_state` is the host's own `RunScopedState`
  object for the crate's handle (a weak registry in
  `bind/contracts_core/run_state.rs`), kept in step both ways at each call of
  the round (`RunStateHostSync`: pull before, push after; the tool's own
  writes are read back when it returns).
- `truncated_tool_call_policy` builds `TruncatedToolCallRecoveryPolicy` of
  the core set over the round's own dispatch; without that policy a call cut
  short outside the output cap is refused rather than dispatched.
- `synthesize_missing_tool_results` pairs a teardown's orphans (see the
  last bullet of this list for the one case it refuses).
- The snapshot still writes the breaker's keys as constants; `RoundState`
  holds the live values.
- `query/helpers.rs::synthesize_missing_tool_results`
  (`query.py:13199`) is built: over a dangling `tool_use` it inserts, right
  after the assistant message that made the call, an `is_error` tool result
  holding the `tool_result_interrupted` prompt text, once per call id. It is
  `Unbuilt` only when the engine has a host prompt provider, because that
  text is then a host call which the seam has no drive context for. The
  Python `ToolDispatcher` class and the module's other names are the
  facade's stand-ins.

## Known differences

- The soft cap counts under the run state's own lock rather than awaiting the
  host's lock object. What `cap_state.lock` holds afterwards is the pin's:
  the lock it had, else the run's shared tool lock, else - when neither is
  there or neither has `__aenter__` - a fresh `asyncio.Lock` made by the
  binding when it writes the state back
  (`ToolCallSoftCapState::lock_minted`; `test_dispatch_soft_cap_lock.py`). The run
  state is read from the host's object when a dispatch starts and written
  back when it ends; the soft cap's counts and warnings are taken from the
  host's object only when the host changed them since the last write-back,
  so a dispatch that starts while another has counted and not yet written
  back keeps that count. A run state that cannot be read in or written back
  fails the dispatch with the error.
- `InMemoryBlobStore._store` and `InMemoryEventStream._streams` are
  read-only mappings read off the native adapters when asked; a write
  into them raises `TypeError` instead of reaching the store.
- `ToolResult.evidence_records` holds the caller's objects as given (a list
  stays a list where Pydantic would make a tuple); the reference's
  validator runs at construction.

- `InMemoryToolOutcomeStore.list_run` returns the stored record objects
  as the pin does; arguments of the store's methods are read when the
  coroutine runs, except `discard`'s ids, read at the call.
- `tool_preconditions` reads a call's arguments through `items()` once
  (a mapping without `items` raises even with no placeholder).
- `derive_satisfied_from_messages` decodes `arguments_json` with the
  crate's lenient `json.loads` (`NaN` becomes `null`, a value no path
  field holds).

- A `$regex` matcher is read as `re` reads it (`runtime::text_analysis::pyre`:
  look-arounds and backreferences included) and compiled once per pattern;
  one `re` refuses is no match, as on the pin. One `re` reads and the crate
  does not (`\N{...}`) reads as one that could match - the call goes the
  serial way - with one WARNING `DIAG query.hook_matcher.regex_unread`
  naming the pattern, not one per call (`test_dispatch_hook_regex_unread.py`).
- A subclass of `ToolDispatcher` calls `super().__init__(registry=..., ...)`,
  bound by the pin's signature, and assigns `self._roles` and the other
  attributes itself, as on the pin (`test_dispatch_subclass_init.py`).
- `_record_chunk_write_success` keys the chunked path on the call's path
  argument alone.

- `HttpDnsAllowlistPolicy` in the crate lowercases a host with Rust's full
  lowercase mapping (`py_lower`), the same mapping as `str.lower` but of Rust's
  Unicode version; the binding lowercases its sets with `str.lower` itself and
  reads deferred hosts with `urllib`, so only a non-ASCII host read natively could
  differ.
- `has_metachar_or_env`, `preview_widen`, `grant_covers`, `apply_widen` take a
  `str` command; a lone surrogate in it raises `UnicodeEncodeError` instead of
  being matched.
- `stricter_permission_mode` and `narrow_child_capabilities` read modes and
  tool names as `str` (a non-`str` raises `TypeError`).

- A call of one of the private helpers that its signature refuses raises the
  interpreter's `TypeError` type with PyO3's wording.
- `_invoke_tool_raced_with_cancel` refuses an `effective_timeout` that is not
  a finite number (`ValueError`); the pin hands it to `asyncio.wait_for`.

## Files

Every file this area owns matches a pattern of `export/owners.d/dispatch.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/dispatch.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/dispatch.toml`, `export/gate/log_messages.d/dispatch.toml`,
`export/gate/gate.d/dispatch.toml` (its checks) and `export/facade/native.d/dispatch.toml` (the
names the extension builds for its modules).
