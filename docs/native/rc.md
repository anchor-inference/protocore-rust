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
- **Pydantic's own model** (`types/runtime_constants/subclass.py`, loaded by the
  extension as `protocore.contracts._loop_constants_model`) answers where the snapshot
  cannot:
  - an input the crate refuses is validated by a Pydantic model with the class's
    `model_fields`, `frozen=True, extra="forbid"` and the crate's relationships as its
    model validator, so the `ValidationError` is the pin's — types, `loc`, `input`,
    `ctx`, title; a value Pydantic takes and the snapshot cannot hold (an integer past
    64 bits, a non-finite float) is taken: the instance reads, dumps and compares the
    value given, the snapshot holds the nearest bound or the default, and a native
    reader (`derive_budgets`, a turn) refuses it with `OverflowError` rather than
    compute with another number;
  - a Python subclass (`class HostConstants(LoopConstants)`: fields, overridden
    defaults and constraints, model validators, methods, class keywords) has its body
    taken off it at its `class` statement and replayed onto a Pydantic model whose base
    is its parent's model. That model validates, dumps, copies, describes
    (`model_fields`, `model_json_schema`) and compares for the subclass; the instance
    is the extension's object, holding the snapshot of the base fields for the crate
    and every value in its dictionary. The enterprise's `HostConstants` (655 fields and
    a model validator) answers 19 probes as on the pin.
  - a field typed `LoopConstants` in another model validates through `model_validate`
    and dumps through `model_dump`.
  Not the pin's: `isinstance(rc, pydantic.BaseModel)` is false (a strict expected
  failure in `test_rc_loop_constants.py`), and reading a field off the subclass itself
  raises `AttributeError` with Python's message, not Pydantic's.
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

- **`json_utils`** (`crates/protocore/src/json_utils.rs` and `json_utils/`): the
  reference module's answers are `json.loads`' and `ast.literal_eval`'s, so the crate
  carries both. `decode.rs` is the C scanner of CPython 3.12-3.14 (NaN and the
  infinities, lone surrogates raw and from `\ud800`, a repeated key keeping its first
  place and last value, every refusal's message and code-point position; 3.13+ names a
  trailing comma), `literal.rs` the literal rescue (tokenizer, `eval` grammar and
  `literal_eval`'s walk: prefixes and escapes, number forms, implicit concatenation,
  comments, continuations, indentation, 200 nested brackets, keys of any hashable kind,
  the uncaught `OverflowError`), `encode.rs` `json.dumps`, `thinking.rs` the four
  patterns with Python's case folding and `\s`. Text is `PyStr` (code points, lone
  surrogates kept, stored as `surrogatepass` UTF-8), values are `Value`/`Key` with
  Python's `==` and dict-key equivalence (`1 == 1.0 == True`), integers of any size
  (`bigint.rs`); `json.loads` returns one `NaN` object, so a container's `NaN` equals
  another's (the binding hands out `json.decoder.NaN`), and a document that is JSON
  `null` reads as "nothing parsed" from `PartialJSONParser`, as in the reference. `parse.rs` holds the module's functions, the atom-based repair, the
  accumulator; `view.rs` the incremental view and the robust stream parser over a
  `TreeBuilder`, so the binding builds Python objects directly (a snapshot copies the
  open spine and shares finished containers, as the reference's does). What the
  running interpreter decides - version, `sys.get_int_max_str_digits()`, warning
  filters (a `SyntaxWarning` turned into an error refuses the rescue), `\N{...}`
  names, NFKC identifiers - is a `PythonHost` the binding installs per call
  (`host::with_host`); native callers get CPython 3.12's defaults. `loads_lenient`
  maps a reference-accepted document to plain `serde_json` (lone surrogate to
  U+FFFD, non-finite to `null`) for native consumers of model arguments.
- **The Python module** (`bind/rc/json_utils/`): all 55 names of the pin, functions
  over `str` with Python's values and exceptions (`OutputParserException` /
  `JSONNestingDepthExceeded` of the facade, `__cause__` a real `JSONDecodeError` or the
  rescue's refusal, `from None` kept), the classes with the reference's attributes
  (`RobustStreamingJSONParser.streaming/partial/_view` are the live parts),
  `JsonOutputParser` validating with the model's `model_validate` and a lazy
  `parse_stream`; `_json_diff`, `_normalise_literal`, `_coerce_generation_text` walk
  the Python objects themselves. `MAX_DATA_NESTING_DEPTH` (200) and
  `MAX_STRUCTURED_JSON_CHARS` come from `crate::constants` (the leaves area), which
  holds the pin's values.

Not built, by design:

- A document nested past 5 000 levels is `RecursionError` natively (CPython reaches
  some tens of thousands before its stack runs out); the module's own bound is 200.
- A `max_depth` past `i64` is clamped (the refusal's message shows the clamped value);
  a non-`int` `max_depth` is a `TypeError` at the call, not at the first bracket.

## Checks

- `crates/protocore/tests/golden_runtime_constants.rs` replays
  `export/gate/golden/runtime_constants.jsonl` (written by
  `export/gate/golden_cases/runtime_constants.py` in the reference environment): defaults,
  accepted documents, refused ones with Pydantic's errors, `long_run`, budgets, estimates.
- `crates/protocore/tests/golden_json_utils.rs` replays `export/gate/golden/json_utils.jsonl`
  (14 719 cases answered by the pin on CPython 3.14, the gate's interpreter: `json.loads`, the
  rescue, the parses, repair of 5 000 generated truncations, streams, warnings) and the
  hand-written cases as CPython 3.12, 3.13 and 3.15 answered them (`json_utils-py312.jsonl`,
  `-py313.jsonl`, `-py315.jsonl`); written by
  `export/gate/golden_cases/json_utils.py`.
- `crates/protocore-py/tests/test_rc_json_utils.py` runs one scenario script on the pin and
  on the wheel in child interpreters and compares the transcripts section by section
  (values with NaN, surrogates, big integers and key kinds kept apart; exception class,
  message, cause and `__suppress_context__`; warnings; the digit limit; object sharing in
  stream snapshots; `JsonOutputParser` with a Pydantic model).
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
