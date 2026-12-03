# Native port: area `policies`

Turn policies and the loop strategies around them.

Written by this area only (`export/owners.d/policies.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Translated in the crate, bound to Python (`crates/protocore-py/src/bind/policies/`):

- `deadline_clock`, `loop_guard` (pure functions);
- `usage.TokenUsage`, `usage_ledger`, `lanes`, `telemetry`: the slotted dataclasses are native
  (`records.rs`), the functions work on the objects the host holds and ask the crate for what they decide;
- `execution_profile` (`execution_profile.rs`): the plan mask over `ToolVisibilityPolicy`;
- `loop_strategies` (`loop_strategies.rs`): `PLAN_TOOL_NAME`, the schema, the definition, the fallback
  instruction, `_parse_plan_text`, `select_strategy`, `_is_fallback_worthy`, `DirectStrategy` and the part of
  `DeepStrategy` that does not build the plan request (`_validated_plan_args`, `_append_plan_turn`,
  `_record_plan_usage`, `_reasoning_step_payload`, `_plan_turn_reasoning`).

Reached from the turn (`query/mod.rs` implements the hosts for `QueryEngine`):

- `turn_policies::run_settled::maybe_run_settled_event` over `SettledHost`;
- `turn_policies::effort_classifier::classify_reasoning_effort` over `EffortHost` (`Send + Sync`: the
  host is held across the classifier's await);
- `correctness_bind::commit_usage` as `_policy_commit_usage` while the usage ledger is off (no row is
  written; with the ledger on the turn raises `Unbuilt`).

`correctness_bind` (`bind/policies/fire_lifecycle.rs`): `fire_lifecycle` and `lifecycle_registry`. As on the
pin, `fire_lifecycle` asks `lifecycle_registry` by its module name: while the host has replaced it, a direct
call goes through the replacement (the pin's steps, the dispatch of whatever registry it answers), and a turn
opened then is refused with `UnbuiltError` - the native turn reads the engine's registry itself and would not
call it (`test_policies_lifecycle_registry_wheel.py`).

Bound on the engine object (`bind/policies/engine.rs`): `record_tool_call`, `tool_call_ledger`,
`tool_call_ledger_truncated`, and the slots `_live_reasoning_effort`, `_classified_reasoning_effort`,
`_reasoning_effort_classified`, `_run_settled_emitted`, `_tool_call_ledger_seq`, `_tool_call_ledger_truncated`.
`_tool_call_ledger` is not a slot: the pin's attribute is the list itself, and a copy would take an
`append` silently.

`turn_policies` (`bind/policies/registry.rs`): `TURN_POLICY_ORDER`, `_order_index`, `TurnPolicyRegistry`
(the host's policy objects in the core's order, indexed by coordinate at construction, `merged_with`,
`at`); `RunCounter` is the pin's dataclass. `TurnPolicyRegistry.apply(turn)`, a consultation the host
drives, is a native async iterator over the policies at `turn.coordinate`: each answers into a fresh
`TurnPolicyOutcome` on the host's own `turn`, the grants accumulate into one outcome the turn is left
holding, the first answer other than `proceed` ends it. The turn itself consults its set natively.

A policy object of the core set that the host wrote to (a monkeypatched
step of its salvage, say) runs in a native turn as the host's policy of its
name, in the place of the core's of that name: the pin's turn runs the very
objects the set holds, so a change to one is a change to every run. A write
sets a process-wide flag (`MODIFIED`), and a turn asks it before it takes the
GIL, so a turn over the set as built takes no lock; while any object is
changed, every turn of every engine reads the set once at its start. A set
the host cannot be read for (an error of the read) ends the turn with that
error and does not run on the core's policy in its place. A policy asks the
engine to write through `persist_snapshot`, the public name, which the host
may replace on the instance (a test double that watches what a policy
asks); the driver's own writes keep asking `_persist_snapshot`, as on the pin
(`engine/host.rs`, `policy_persist_snapshot`).

A policy object of `_CORE_TURN_POLICIES` (`bind/query_a/core_policies.rs`) applied as it was built -
by a registry, by the host, or installed on an engine - runs as the crate's policy of its name; with one
of its callables replaced it runs through the callables like any host-built policy. An engine given such
an object in `turn_policies` leaves that name to the core's own set, which is what the merge by name
gives.

`run_mode="deep"` runs natively: the turn's round calls `query::strategy::prepare_deep_turn`
(`DeepStrategy.prepare_turn`, the plan call with `surface_names` and the provider stream through
`loop_strategies::NormalisedDeltas`) before the action stream, and a host may drive `prepare_turn` itself
(`crates/protocore-py/tests/test_policies_deep_strategy_engine.py`).

The policy classes a host builds from its own callables (`bind/policies/classes.rs`):
`AnswerFloorPolicy`, `CancellationPolicy`, `EmptyCompletionGuardPolicy`, `EmptyModelTurnPolicy`,
`LongFileConvergencePolicy`, `OutputCapRecoveryPolicy`, `ProviderFailurePolicy`, `StreamLoopGuardPolicy`,
`RunCeilingsPolicy`, `TerminalToolFinishPolicy`, `TruncatedToolCallRecoveryPolicy`. Each is a subclassable
native class with the pin's keyword-only constructor (the callables kept as `self._<name>`), `name` and a
`frozenset` of `coordinates` on the class. Its decision is the crate's policy of the same name, built per
application from what `self._<name>` holds at that moment (`host_fns.rs` adapts each callable, keeping the
host's own event and wait objects so they reach the consumer and `parked_event` as the host made them).
`apply(turn)` is an async generator over the facade's `TurnContext` (`host_turn.rs`): the turn's `engine`
is read natively when it is the native `QueryEngine` (a policy in a host's `TurnPolicyRegistry`, consulted
by the turn), member by member otherwise (`host_engine.rs`); what the policy writes to the turn's flags,
outcome and `stored_stream_error` reaches the host's objects before each event and when it returns. A
turn with no host policies never enters this code (`inline_host_calls` stays 14).

Also built: `output_cap.RESUME_PROMPT` and `TruncationSalvage` (native dataclass),
`truncated_tool_call._CHARS_PER_LINE` / `_ESTIMATE_TARGET_BYTES`, `provider_failure._classified_reason` /
`_says_retryable` / `_wind_down_may_help`, `sibling_walk.prose_gate_just_injected` /
`dispatch_parking_holds` / `park_deferred_hold` (the crate's walks over the host's run, the waits appended to
the host's `parked`), and `loop_strategies._logger`, `_plan_max_tokens`, `_normalised_deltas`
(`plan_stream.rs`, a native async iterator). `test_policies_classes_parity.py` holds all of them to the pin.

Differences from the pin, loud:

- a subclass that replaces a private step of the pin's class (`_recover`, `_converge`, `_cut_mid_call`, ...)
  is refused with `UnbuiltError` when the policy is applied: the native policy runs its own step and would
  never call the replacement. Replacing `apply` (and calling `super().apply`) works as in the pin;
- a `LongFileDrive` that yields an item that is neither a `bool` nor a `TurnEvent` raises where the pin
  passes the object on.

Still `_Unbuilt` in the facade: `DeepStrategy.prepare_turn` / `_fetch_plan*`, the rest of
`correctness_bind` (`persist_correctness`, `commit_usage`, `mark_intent_recovery`).

## Files

Every file this area owns matches a pattern of `export/owners.d/policies.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/policies.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/policies.toml`, `export/gate/log_messages.d/policies.toml`,
`export/gate/gate.d/policies.toml` (its checks) and `export/facade/native.d/policies.toml` (the
names the extension builds for its modules).
