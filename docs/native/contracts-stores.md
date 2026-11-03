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
checkout, in the gate's interpreter, 332 questions - validation of every model
(defaults, every field, coercions, every failure, ~80 date forms), constants,
enumerations, error classes, `as_tuple`, `allow`/`refuse`,
`blocked_memory_placeholder`, the dataclasses, `describe_finished_task` and
`SubagentNotFoundError` - into `export/gate/golden/contracts_stores.jsonl`.
`cargo test -p protocore --test golden_contracts_stores` asks the Rust side the
same and compares the answers as JSON text (key order and `1` against `1.0`
count), and checks that a dump reads back to itself exactly when the
reference's does. The gate runs `--check` (`gate.d/contracts-stores.toml`).

## Where this stops

- **Python objects** of these contracts are the types area's (its model base
  over these serde types); the facade still binds stand-ins for this area's
  names, so the unit gate reports the area's own stand-ins until that lands.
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
