# Native port: area `rc`

LoopConstants, config, JSON helpers, token estimates, the RC generators.

Written by this area only (`export/owners.d/rc.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Built and answering the pin:

- **`LoopConstants`** (`crates/protocore/src/contracts/runtime_constants.rs`). Its 264
  fields, defaults, the lax reading of a document and every field constraint are generated
  (`runtime_constants/fields.rs`) from `export/generated/runtime_constants_catalog.json`,
  which `export/scripts/extract_rc_catalog.py` reads off the pin's `runtime_constants.py`;
  `export/scripts/gen_runtime_constants.py` writes the Rust. Both run in the gate
  (`gate.d/rc.toml`: `rc_catalog`, `runtime_consts`). The relationships between fields (the
  model validator) are translated by hand. A snapshot is not `Clone`: it is shared as
  `Arc<LoopConstants>` (`SharedLoopConstants`). `validate()` checks every field constraint,
  then the relationships, with Pydantic's error types and messages; `from_document`
  validates, `read_document` and `with_update` do not (`model_copy`), and serde
  deserialisation validates, so a snapshot such as `longfile_plateau_min_mutations = 0`
  never reaches the code that divides by it.
- **The Python class** (`crates/protocore-py/src/types/runtime_constants.rs`) is the model
  base of the types area over that `Arc`; `long_run()`, `LONG_RUN_LOOP_GUARD`.
  `model_fields` holds Pydantic's own `FieldInfo` per field, built on first use from the
  model catalog's annotation and description, the instance's defaults and the constraints
  and extras the crate carries (`DECLARED_CONSTRAINTS`, `DECLARED_EXTRAS`), so reflection
  (`group_from_model`) reads `metadata`, `json_schema_extra` and `get_default()` as on the
  pin. `model_json_schema`, repr, pickling come from the model base.
- **Token estimate** (`runtime/token_counting.rs`): the partition of the pin, equal to
  `estimate_tokens_python` for every text and tuning. `protocore._native.estimate_tokens`
  (`bind/rc/estimator.rs`, published through `python/protocore/_native.py`) is the native
  estimator the pin's `runtime/token_counting.py` imports; zero ratios, infinite and NaN
  sums raise what Python raises, a sum past `i64` is a Python int, lone surrogates count as
  Latin characters as they do in Python.
- **Budgets** (`runtime/context/budgets.rs`): `derive_budgets`, `TokenBudgets` (a frozen
  dataclass look-alike in Python: construction, `__match_args__`, eq/hash/repr,
  `FrozenInstanceError`).
- **Provider** (`runtime/runtime_constants.rs`): `StaticRuntimeConstantsProvider` (the
  snapshot in `_snapshot`, `get` awaitable), `default_runtime_constants`.
- **Constants registry** (`contracts/config.rs` for descriptor data, coercion, value
  checks and the structural rules; `bind/rc/config.rs` and `bind/rc/registry.rs` for the
  Python objects): `ConstantSpec`, `InvariantViolation`, `_Invariant` / `GroupInvariant` /
  `CrossGroupInvariant`, `SpecOverlay` on the model base (an annotation, a default and a
  predicate held as the host's objects); `ConstantGroup` keeps the objects it was built
  from; `ConstantsRegistry` keeps `_owning` / `_provisional` / `_cross_group` and calls
  through methods, so a host subclass is honoured; the loop's relationships are native
  callables compared as Python compares.

Not built yet:

- **`json_utils`**: `crates/protocore/src/json_utils.rs` is still the previous translation
  (a3) and none of the 55 names of `protocore.json_utils` is published; 86 upstream nodes
  (`test_json_utils.py`, `test_json_utils_streaming_perf.py`) are stubs. Next: port the
  a26 module (repair, `structured_json_candidates`, the incremental partial view and the
  robust streaming parser with surrogate pairs held as Python holds them,
  `JsonOutputParser`) and publish it.

## Checks

- `crates/protocore/tests/golden_runtime_constants.rs` replays
  `export/gate/golden/runtime_constants.jsonl` (written by
  `export/gate/golden_cases/runtime_constants.py` in the reference environment): defaults,
  accepted documents, refused ones with Pydantic's errors, `long_run`, budgets, estimates.
- `crates/protocore-py/tests/test_rc_loop_constants.py` compares the estimator, the field
  infos, the loop group, the registry's repair and the budgets with the pin in a child
  interpreter.
- `tests/test_constant_readers.py` and `tests/test_documented_constants.py` scan the pin's
  sources and documentation, not the wheel: their 17 passes are `source_shape` and need an
  entry in `export/source_shape_exceptions.toml` (the gate area's file).

Every file this area owns matches a pattern of `export/owners.d/rc.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/rc.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/rc.toml`, `export/gate/log_messages.d/rc.toml`,
`export/gate/gate.d/rc.toml` (its checks) and `export/facade/native.d/rc.toml` (the
names the extension builds for its modules).
