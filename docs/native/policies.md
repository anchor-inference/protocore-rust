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
`at`); `RunCounter` is the pin's dataclass. `TurnPolicyRegistry.apply` driven from Python raises
`UnbuiltError`: the turn consults the registry natively.

Not reached yet: `loop_strategies::NormalisedDeltas`, `surface_names` and `DeepStrategy.prepare_turn` (the
turn refuses `run_mode="deep"`: the plan stream needs the stream area's idle watchdog as a reusable wrapper
and the request manifest).

Still `_Unbuilt` in the facade: the thirteen policy classes (their constructors take host callables - the
adapters of `rt::callable`; no node of the subset builds one directly), `DeepStrategy.prepare_turn` /
`_fetch_plan*`, the rest of `correctness_bind` (`persist_correctness`, `commit_usage`, `mark_intent_recovery`), `_normalised_deltas` as a Python generator.

## Files

Every file this area owns matches a pattern of `export/owners.d/policies.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/policies.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/policies.toml`, `export/gate/log_messages.d/policies.toml`,
`export/gate/gate.d/policies.toml` (its checks) and `export/facade/native.d/policies.toml` (the
names the extension builds for its modules).
