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

Translated in the crate, not reached from the turn yet (the integrator calls them):

- `turn_policies::run_settled::maybe_run_settled_event` over `SettledHost`;
- `turn_policies::effort_classifier::classify_reasoning_effort` over `EffortHost`;
- `loop_strategies::NormalisedDeltas` (`_normalised_deltas`), `surface_names`; `StrategyEngine` takes the
  real `ContextBundle`.

Still `_Unbuilt` in the facade: the thirteen policy classes and `TurnPolicyRegistry` (their constructors take
host callables - the adapters of `rt::callable` - and the registry is read by the engine's `turn_policies`
slot), `DeepStrategy.prepare_turn` / `_fetch_plan*` (they need the loop's request builder), `correctness_bind`
(called by the loop with the engine), `_normalised_deltas` as a Python generator.

## Files

Every file this area owns matches a pattern of `export/owners.d/policies.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/policies.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/policies.toml`, `export/gate/log_messages.d/policies.toml`,
`export/gate/gate.d/policies.toml` (its checks) and `export/facade/native.d/policies.toml` (the
names the extension builds for its modules).
