# Native port: area `contracts-core`

Data contracts of the core in Rust (25 modules); their Python objects are the types area's.

Written by this area only (`export/owners.d/contracts-core.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

Every module of the area is translated from the pin. A model of the
reference is a Rust struct whose serde form is the reference's JSON dump, and
whose reading is Pydantic's JSON lax mode. A dataclass is a plain struct, a
`StrEnum` is a Rust enum (`str_enum!`: `as_str`, `ALL`, `FromStr`, serde as
the value), an exception is a `thiserror` type. The Protocols of these modules
are port traits (`crate::ports`, see [ports](ports.md)), not types here.

The whole area is checked against the pin by the golden test
`crates/protocore/tests/golden_contracts_core.rs`. It replays
`export/gate/golden/contracts_core.jsonl`, which
`export/gate/golden_cases/contracts_core.py` records with the pinned package's
interpreter (`<pinned python> export/gate/golden_cases/contracts_core.py`):

- model cases: for every model of the area, input JSON → accepted or refused
  as `Model.model_validate_json` did; when accepted, equal to
  `model_dump_json()`. A value made by a default factory (uuid, now) is checked
  for its shape only. A set field is compared sorted.
- scalar cases: Pydantic's lax `int`, `float`, `bool` and `datetime`; for a
  `datetime` refusal, the error type and text too;
- call cases: digests, manifests, step settings, the recovery decision,
  interrupt resolution, the verification transition table, the attempt-ledger
  outcome, payload-by-reference, rank fusion, tool groups, the verdict lift.

### Stable API other areas build on

- `contracts::types::Timestamp`: a Python `datetime` as Pydantic reads and
  writes it in JSON. `parse_str`, `from_json` and serde `Deserialize` accept
  what Pydantic's lax `datetime` accepts. The parser is the `speedate` crate,
  pinned at `=0.17.0`, the version the pinned pydantic-core uses, called in
  pydantic-core's configuration (fractions past the microsecond cut, unix
  time read as UTC with its unit inferred): RFC 3339 variants, a bare date
  (naive midnight), a unix time in seconds or milliseconds as a number or a
  numeric string. The bare-date fallback reports the date's error, and a JSON
  integer of nineteen or more digits is a type error. `to_iso` and serde
  `Serialize` write Pydantic's form: `.ffffff` only when not zero, `Z` for a
  zero offset, `±HH:MM` otherwise (the seconds of an offset cut, its sign
  kept), nothing for a naive value. `from_python_parts` holds a Python
  `datetime` whose offset has seconds or reaches a whole day, and
  `with_python_values` lets serde read the text such a value is written as
  back as the value itself; the binding uses both so that every `datetime`
  field answers as the pin's (`test_contracts_core_datetime_parity.py`, no
  difference allowed). Equality,
  order and hashing are Python's: a naive value never equals an aware one, and
  the two have no order between them. `TimestampError { kind, detail }`
  carries Pydantic's error type and `ctx["error"]`; its `Display` is
  Pydantic's `msg`.
- `contracts::types::SkillManifest`: `id`, `name`, `description`,
  `tenant_id: Option<String>`, `bundle_ref: Option<String>`,
  `SkillManifest::new(id, name, description)`.
- `contracts::types::ContractModel`: `from_json` / `from_json_str` (read, then
  `validate()`), `to_json` (the dump). `validate() -> Result<(), String>` holds
  the reference's validators and bounds, nested models included.
- `contracts::types::lax`: the crate's one set of Pydantic lax coercions -
  `int`, `float`, `bool` as `*_from_value` (failing with a `Fault`: error type
  and message), as serde `deserialize_with` functions, and the document reader
  with `ValidationError.errors()`-shaped failures (`lax::document`, used by the
  store contracts); plus Python's own `int()` / `float()` of a string
  (`python_int`, `python_float`).

### Where the Rust form differs, and why

- A JSON value cannot hold a non-finite float or a lone surrogate. The
  metadata validators therefore keep only the depth check
  (`reject_runaway_nesting`). `ToolCall.arguments` holds what the
  reference's JSON dump of the call holds: a model's argument text goes
  through a reader compatible with `json.loads`, where `NaN` and the
  infinities become `null` and a lone surrogate becomes U+FFFD. That reader
  belongs to `json_utils`.
- At the Python binding the same models answer for a non-finite float as the
  reference does, which the document cannot hold (`docs/native/types.md`,
  "A non-finite float in a field that holds data"): `RetryBudgetState` takes
  `max_tokens=inf` (a bucket that never runs dry) and `token_ratio=inf`, reads,
  dumps (`inf` in `model_dump`, `null` in `model_dump_json`), copies and pickles
  them as given; `EvidenceRecord.metadata` and `RequirementsManifest.requirements`
  refuse a `NaN`, whether it comes in a mapping or in JSON text, with the pin's
  `ValidationError`.
- An integer field is an `i64`. Pydantic takes a Python int of any size, from
  a string or JSON alike (`"99999999999999999999"`, `9223372036854775808`); the
  crate refuses one past `i64` with `int_parsing_size`, which Pydantic gives only
  for a string of more than 4 300 digits. `python_int` (Python's `int()`) answers
  `None` there. (`LoopConstants` is the exception: its Python class takes such a
  value through Pydantic's own model, `docs/native/rc.md`.) A `bool` read from a
  JSON integer of nineteen or more digits is `bool_type`, as Pydantic's parser
  reads it as a big integer; eighteen digits and fewer are `bool_parsing`.
- `python_int` / `python_float` read decimal digits of every script and wide
  whitespace as the running interpreter does (its Unicode database: 15.0 on
  CPython 3.12, 15.1 on 3.13, 16.0 on 3.14).
- A set field (`ToolVisibilityPolicy`, `CandidateBundle.reader_capabilities`)
  is kept sorted. Python iterates a set in an order that changes from process
  to process.
- `ToolResult.evidence_records` read from JSON must be empty. The reference
  accepts only `EvidenceRecord` instances there.
- `ToolContext.metadata`, `RunScopedState.run_metadata` and `.host` are
  `MetaMap`s, in which a value is JSON or a `HostValue` of the host.
- `RunScopedState` is a handle (`Arc`), and its equality is identity. Its data
  is reached in `with(|data| ...)` under a `LevelLock` at `Level::Cell`.
  `rc`, `tool_shared_state_lock`, `tool_error_counter`, `adaptive_safety_band`,
  `session_grants` and the tree permit are `HostValue`s, and `cancel_event` is
  a `CancelEventPort`. The run-tree ledger and the concurrency budget are
  trait objects (`RunWorkLedgerState`, `SubagentTreeBudgetState`). They are
  minted and restored through `RunAllowances`, which the types of
  `runtime::{run_work_budget, subagent_budget}` implement.
- `RunScopedData.host_sync` (`RunStateHostSync`, `contracts/run_state.rs`)
  is the handle's way to the host's own object of the same state, `None` for
  a state the crate made. `pull(cx)` reads into the handle what the host's
  object holds now; `push(cx)` writes into the object what the crate wrote
  into the handle. `RunScopedState::pull_from_host` / `push_to_host` call
  them, and the tool round does so around each tool call
  (`dispatch/serial.rs`), so an assignment to a field after the state was set
  reaches the next native read, and a streak or a satisfied precondition the
  dispatcher wrote reaches the object the host's tool is handed. Both are
  additive: a handle without a `host_sync` skips them.
- The binding's `HostSync` (`bind/contracts_core/run_state.rs`) holds the
  Python object by weak reference, since the object holds the handle. It runs
  on the loop's thread (`drive.inline_blocking`) when a drive is running, else
  under `py_try_enter`. `native_handle` is the pull; `push_native_writes` is
  the push, and it names every field of the handle so a new one does not
  build until it is classified (host-held and copied one way, or written by
  the dispatcher). Objects whose handle the crate holds are kept in a weak
  registry (`host_state` finds the object of a handle), and the handle now
  carries the run's metadata envelope (`run_metadata`) too.
- `contracts::tools::with_metadata(&ToolContext, MetaMap) -> ToolContext` is
  `context.model_copy(update={"metadata": metadata})` over the bag
  `copy_metadata` gave: a caller that stamps its own keys builds a new bag and
  never writes into a context's bag directly. Additive, with
  `copy_metadata` / `has_metadata`.
- `TurnContext`: `flags` and `outcome` are shared cells (`TurnFlagsCell`,
  `TurnOutcomeCell`, `Level::Turn`), and a clone shares them. A callback the
  loop does not offer is `None`.
- `LLMError` and its subclasses are one `LlmError` with an `LlmErrorKind`.
  `classify_transport_exception` reads a `Raised`, which has no cause chain
  and no `errno`. The host side answers those cases.
- `recoverable_after` / `mint_recovery_budget` take `RecoveryBounds` (the five
  constants they read) instead of the whole constants object.
- `RetrievalSettings::from_constants` is not here yet: it reads
  `LoopConstants`, which the rc area brings.

### Differences from the pin

`test_contracts_core_parity.py` asks the pin and the wheel the same questions; the answers
that are not the pin's are these, and a listed entry that stops differing fails the
test (`test_every_listed_difference_is_still_one`).

| Entry | Kind | What the wheel does |
|---|---|---|
| `*.construct_unvalidated` (25 questions) | loud | `TypeError` naming `model_construct` where the pin stores a value its field would convert (a list for a set field); `docs/native/types.md` |
| `dc.*.delattr` of a native dataclass (7 questions), `rs.delattr_field` | loud | `AttributeError: property has no deleter` where the pin's dataclass deletes the field, or puts it back to its class default (`RunScopedState`). A native dataclass holds its fields in a Rust struct; a deleted field has no representation in it, and an object without a field is not a state any consumer reads |
| `al.share_models` | quiet, justified | a dict of models given as `AttemptLedger.declared_deliverables` is read back as new, equal models (`is` is false); a list given for `attempts` / `verifications` keeps the caller's own. A mapping of models is not a mirrored field of the base, whose dump writes the values as data |
| error wording | loud both ways | an exception the interpreter words with the class name says `protocore.contracts.x.Class`; PyO3 words an argument error without "keyword-only" |

No longer different: `del` of a declared field on a mutable model (`RunState`, `RetryBudgetState`, `AttemptLedger`), the assignment of a read-only property, an undeclared private name
and the assignment of an unknown name to a frozen dataclass answer as the pin
(`rb.assign.threshold`, `al.private.unknown`, `*.setattr.unknown` left the lists), and a
non-finite number in a container or in `RetryBudgetState` is the pin's
(`rb.full.bad.10`, `NAN_IN_JSON_TEXT` left the lists).

### Known gaps of the state sync

- `push` writes the five fields the dispatcher owns (`consecutive_error`,
  `transport_down`, `transport_down_injection_pending`, `string_type`,
  `satisfied_preconditions`) from the handle every time, whether or not they
  changed. The pull that precedes it is the re-read after the host's tool
  returned (`call_async_then`), so a host write to one of these fields during
  the rest of the dispatch, after that read, is overwritten. In the pin there
  is one object and no such window.
- An error of a pull or a push is logged (`protocore.contracts.run_state`,
  warning) and the turn goes on with the handle as it was; it is not raised.
- The pull happens around a tool call, a snapshot and a resume. The
  transcript state reads the handle without a pull.
- The tree's allowances are shared, not copied: `run_work_ledger` and
  `subagent_tree_budget` of the native types hand the handle their crate
  object (`RunWorkLedgerState::as_any_arc` / `SubagentTreeBudgetState::
  as_any_arc` lead back), and what the crate minted or a resume restored is
  put on the host's fields as the native type. A field the host set to
  `None` keeps the crate's allowance (it is put back on the field), where
  the pin's next `ensure_*` would mint a fresh one. An allowance of the
  host's own type is named in `foreign_allowance`, and the snapshot refuses
  it.

A change of `tool_roles`' Rust API changes `crates/protocore-py/src/types/tool_roles.rs` too: ask the types area.

## Files

Every file this area owns matches a pattern of `export/owners.d/contracts-core.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/contracts-core.toml` (the upstream tests that answer
for it: none, the Python tests of these modules belong to the binding), `export/gate/native_exceptions.d/contracts-core.toml`,
`export/gate/log_messages.d/contracts-core.toml`, `export/gate/gate.d/contracts-core.toml` (its checks)
and `export/facade/native.d/contracts-core.toml` (the names the extension builds for its modules).
