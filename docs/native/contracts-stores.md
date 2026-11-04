# Native port: area `contracts-stores`

Data contracts of the stores in Rust (9 modules); their Python objects are the types area's.

Written by this area only (`export/owners.d/contracts-stores.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

The data of all nine modules is in `crates/protocore/src/contracts/`, at the pin:

| Module | In Rust |
|---|---|
| `memory` | `MemoryScope` (`member_name()` gives `global_`), `DEFAULT_RECALL_SCOPES`, `ScopeRef` (`as_tuple`), `MEMORY_SOURCE_KINDS`, `MemoryProvenance`, `MemoryRecord`, `MEMORY_KINDS`, `MemoryWriteDecision`, `MemoryWriteResult`, `MemoryHit`, `MemoryWriteRequest`, `MemoryWriteVerdict` (its validator, `allow`, `refuse`), `MEMORY_BLOCKED_PLACEHOLDER`, `blocked_memory_placeholder`, `MemoryError` (the four classes) |
| `workspace` | `WorkspaceScope`, `WorkspaceLifecycle`, `DEFAULT_WORKSPACE_LIFECYCLE`, `WorkspaceScopeRef`, `WorkspaceUnit` (the body as `base64:` in JSON, a bare string as UTF-8, the malformed-body error), `WorkspaceWriteDecision`, `WorkspaceWriteOutcome`, `WorkspaceHit`, `WorkspaceError` (six classes) |
| `background` | `BACKGROUND_TERMINAL_STATUSES`, `TaskKind`, `AgentRef`, `BackgroundTaskView` (a trait: the read-only view the loop reads any pool's record through), `WorkSpec`, `TaskRecord` (`terminal`, `duration_seconds`, `minted`), `describe_finished_task` |
| `search` | `IndexDoc`, `Hit`, `SearchError` |
| `skills` | `SKILL_ENTRY_PATH`, `SKILL_ENTRY_MIME_TYPE`, `SkillIndexEntry`, `SkillUpsertInput`, `SkillFileRef`, `SkillBundle` (over `contracts::types::SkillManifest`, read here by the same document rules), `SkillStoreError` (three classes) |
| `blob`, `session`, `todo` | the error hierarchies |
| `agent_dispatch` | `SubagentNotFoundError` (`requested`, `available`, `suggestion`), `AgentDispatchError` |

An error class of the reference is a variant of one enum per module;
`lineage()` names its classes from itself up to the module's base, as the
reference's `__mro__` does.

### Reading a document: `contracts::types::lax::document`

Every model reads a JSON document by the reference's rules: a `Document`
impl declares the fields in the reference's order, and
`document::validate` / `validate_json` (or the `StoreModel` trait's
`from_json` / `from_value`, or serde's `Deserialize`) apply Pydantic's lax
JSON-mode coercions (`"12"`, `true` and `1.0` as an int, numeric strings and
`"inf"` as a float, `"yes"`/`"off"`/`0`/`1` as a bool), its constraints
(`ge`, `le` - checked first, so `NaN` fails it - `min_length`, `max_length`),
model validators, and report every failure at once as
`ValidationError.errors()` does: `type`, `loc`, `msg`, `input`, `ctx`.
`StoreModel::to_value` is what `model_dump_json()` writes; `validated()`
checks a value built in Rust by the same rules.

Dates are `contracts::types::Timestamp` (contracts-core's), read by its own
`Timestamp::from_json`; `document::datetime` only turns its `TimestampError`
into an error line (`type` = its kind, `ctx.error` = its detail). There is no
second date parser in this area.

The scalar coercions (`int`, `float`, `bool`) are `contracts::types::lax`'s,
the crate's one set (serde's derive, this reader and `LoopConstants` all read
through it); each fails with Pydantic's error type and message, which this
reader turns into an error line.

The reader lives with the coercions it builds on, in `contracts::types::lax`;
nothing in it is about memory.

### Golden

`export/gate/golden_cases/contracts_stores.py --write` asks the pinned
checkout, in the gate's interpreter, 376 questions - validation of every model
(defaults, every field, coercions, every failure, ~80 date forms), constants,
enumerations, error classes, `as_tuple`, `allow`/`refuse`,
`blocked_memory_placeholder`, the dataclasses, `describe_finished_task` and
`SubagentNotFoundError` - into `export/gate/golden/contracts_stores.jsonl`.
`cargo test -p protocore --test golden_contracts_stores` asks the Rust side the
same and compares the answers as JSON text (key order and `1` against `1.0`
count), and checks that a dump reads back to itself exactly when the
reference's does. The gate runs `--check` (`gate.d/contracts-stores.toml`).

## The Python objects

`crates/protocore-py/src/bind/contracts_stores.rs` and its directory build the
names of `export/facade/native.d/contracts-stores.toml`; the facade modules
`python/protocore/contracts/{memory,workspace,background,search,skills}.py` import
them from `protocore._rs`. `blob`, `session`, `todo` and `agent_dispatch` hold only
exception classes, Protocols and aliases, which the facade copies from the pin.

| Kind | Names | How |
|---|---|---|
| frozen models | `ScopeRef`, `MemoryProvenance`, `MemoryRecord`, `MemoryWriteResult`, `MemoryHit`, `MemoryWriteRequest`, `MemoryWriteVerdict`, `WorkspaceScopeRef`, `WorkspaceUnit`, `WorkspaceWriteOutcome`, `WorkspaceHit`, `IndexDoc`, `Hit`, `SkillIndexEntry`, `SkillBundle`, `SkillUpsertInput`, `SkillFileRef` | `frozen_py_model!` over the crate's type; a `dict[str, Any]` field is `mirror`ed, the checks are the crate's document reading |
| dataclasses | `AgentRef`, `WorkSpec` (frozen) | `native_dataclass!` |
| dataclass, not frozen | `TaskRecord` | `mutable.rs`: the same declarations as `native_dataclass!` over fields that take assignment (`terminal`, `duration_seconds`, `minted`) |
| functions | `blocked_memory_placeholder`, `describe_finished_task`, `MemoryWriteVerdict.allow` / `.refuse`, `ScopeRef.as_tuple`, `WorkspaceScopeRef.as_tuple` | the crate's rules; `describe_finished_task` takes any object with the view's attributes: a record of plain values is the crate's to describe, any other shape is worded as the reference words it (each part as an f-string formats it) |
| constants | `BACKGROUND_TERMINAL_STATUSES` (frozenset), `DEFAULT_RECALL_SCOPES`, `DEFAULT_WORKSPACE_LIFECYCLE` (members of the facade's enumerations), `MEMORY_SOURCE_KINDS`, `MEMORY_KINDS` | built on first access |

`RunScopedState` is contracts-core's (`contracts/run_state.rs`), not this area's;
the inventory tests of it wait for that area.

A refused input raises one `pydantic.ValidationError` with a line for every
failure (`bind/contracts_stores/typed.rs`): the crate's document reading finds the
lines, as `model_validate_json` words them (`dict_type` as "Input should be an
object", `json_invalid` for text that is not JSON). `WorkspaceUnit.content` given
as `bytes` or `bytearray` (to a constructor, `model_validate`, or as the `unit` of
an outcome or a hit) is handed to the crate under its own `base64:` prefix: the
shared reading would carry bytes as plain base64 text, which the unit reads as a
UTF-8 body.

### Tests

`crates/protocore-py/tests/test_contracts_stores_probe.py` asks the pin (the
pinned checkout on `sys.path`) and the wheel the same ~2 500 questions;
`test_contracts_stores_parity.py` compares them per model and per group. Where an
answer differs it is one of the known limits below, asserted as such.

### Differences from the pin

The matrix lists three groups of answers where the wheel is not the pin's; each is
asserted in `test_contracts_stores_parity.py` as the limit it is, and a group that
no longer differs fails the test.

| Entry | Kind | What the wheel does |
|---|---|---|
| `<model>.construct`, `.construct_set` (nine models) | loud | `TypeError` naming `model_construct` where the pin stores an unconverted value |
| `workspace.unit.copy.{bytearray,prefixed,text}.*` | loud | `ValueError` / `TypeError` where the pin keeps the value and fails on its JSON dump |
| `<model>.repr`, `.str` | quiet, harmless | the zone of a parsed stamp prints as `datetime.timezone.utc`, the pin's as `TzInfo(0)`; equal, same `isoformat()` |

`workspace.unit.copy.unvalidated.*` (a value the crate's bounds refuse, given to
`model_copy(update=)`) differed quietly in the JSON dump; it no longer does and is
not a limit.

### Known limits (nothing silent)

- **Base: `native_dataclass!` classes take no subclass** (`class S(AgentRef)` is a
  `TypeError`; the pin's slotted dataclass allows it). Loud. `TaskRecord` does take
  one, and a subclass instance has a `__dict__`.
- **Base: a native model is not a `pydantic.BaseModel`** (`issubclass` and
  `isinstance` are false) **and has no `model_config`.** The frozen flag shows as
  `ValidationError(frozen_instance)` on assignment.
- **Base: `model_construct`** refuses with `TypeError` a value its field would
  convert (a stamp as text, a nested model as a mapping): `hit`, `outcome`,
  `provenance`, `record`, `skill_bundle`, `unit`, `write_request`,
  `write_result`, `ws_hit`. Loud.
- **Base: the zone of a parsed stamp** is `datetime.timezone.utc` here and
  Pydantic's `TzInfo(0)` there: equal and hashing alike, shown apart in `repr`.
- **`model_copy(update=)` stores what it is given, and a Rust value cannot hold
  all of it.** `WorkspaceUnit.model_copy(update={"content": b"..."})` keeps the
  bytes (the in-memory workspace of the test support writes bodies this way).
  Where the pin keeps an unconverted value the wheel refuses, loudly: a
  `bytearray` or text as the body raises `ValueError` / `TypeError` (the pin
  keeps it and fails to dump it as JSON). A value the crate's bounds refuse
  (`size_bytes=-5`) reads back and dumps in Python mode and in JSON as given,
  as the pin does. Tested in the matrix.
- **`TaskRecord` fields are class-level properties** (so `isinstance(record,
  BackgroundTaskView)` finds them as a `runtime_checkable` Protocol of properties
  does); assignment and deletion are the class's own `__setattr__` and
  `__delattr__`.
- **Introspection of the class objects**: `type(MemoryWriteVerdict.__dict__["allow"])`
  is a `classmethod_descriptor`, not a `classmethod`, and a property of
  `TaskRecord` is a `getset_descriptor`; behaviour is the pin's.

## Where this stops

- **Python objects**: see "The Python objects" below; they are this area's
  (`crates/protocore-py/src/bind/contracts_stores/`) over the types area's
  model base.
- **Ports**: `IMemory`, `IProvenanceMemory`, `IMemoryWritePolicy`,
  `IMemoryContentScanner`, `IWorkspace`, `IBackgroundTaskPool`, `IWorkPool`,
  `WorkHandle`, `StartWork`, `TerminalObserver`, `IBlobStore`, `ISearchIndex`,
  `ISessionStore`, `ISkillStore`, `ITodoStorage`, `IAgentDispatch`,
  `IDelegationTool` and the alias `SubagentHandle` are the ports area's.
- **One golden case is red, and waits for contracts-core**: `validate-106`
  (`"created_at": "-100000000000000"`). The pin reads an integer string whose
  timestamp is out of range as `datetime_from_date_parsing`;
  `Timestamp::parse_str` answers `datetime_parsing` (same text). The fix is in
  `contracts/types/timestamp.rs`; nothing here works around it.
- **Out of JSON's reach**, handled by the binding: `NaN`/`Infinity` literals
  in a document (the reference's parser reads them) and integers beyond
  `i64` (the reference keeps Python ints; here `int_parsing_size`).
  `model_dump()` in Python mode (bytes, `datetime` objects) is the binding's
  from these values.
- The dataclasses keep the types the reference annotates (`expected_seconds:
  float | None` is `f64` here, where a Python caller may store an `int`).

## Files

Every file this area owns matches a pattern of `export/owners.d/contracts-stores.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/contracts-stores.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/contracts-stores.toml`, `export/gate/log_messages.d/contracts-stores.toml`,
`export/gate/gate.d/contracts-stores.toml` (its checks) and `export/facade/native.d/contracts-stores.toml` (the
names the extension builds for its modules).
