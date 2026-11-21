# Native port: area `snapshot`

Snapshots and their migration.

Written by this area only (`export/owners.d/snapshot.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- `protocore.contracts.snapshot` in the wheel is the pin's file, byte for
  byte (`pin_modules` in `export/facade/native.d/snapshot.toml`; the facade
  generator copies it, `SOURCE_MAP.toml` kind `shim`). A host reads saved
  runs with a candidate core's decoder before it replaces its core: it loads
  that one file on its own, without the package, in a bare interpreter, and
  refuses a file that imports anything but `__future__`, `collections.abc`,
  `hashlib` and `typing` (Daedalus's update drain, `checkpoint_probe.py`).
  The pin's file is such a file. So every name of the module -
  `SnapshotSchemaError`, `UpcasterRegistry`, `UPCASTERS`, the steps,
  `read_schema_version`, `migrate_snapshot` - is the pin's Python, a
  `UpcasterRegistry` a host makes is the pin's class, and
  `QueryEngine.resume_from_snapshot` migrates through
  `protocore.runtime.query_engine.migrate_snapshot`, the name the pin's
  `query_engine` imports, read at the coroutine's first step as the pin's
  body reads its global. A native chain in the resume would buy nothing: on
  3 000 messages it measured 1.15 ms against the pin's 1.18 ms for a
  version-10 payload and 0.001 ms on both for a current one (below), and it
  would answer differently from the pin wherever a host patches the module.
- The extension's chain is `protocore._rs.contracts.snapshot`: the same
  constants, a native `UpcasterRegistry` (`__module__`
  `protocore._rs.contracts.snapshot`), its `UPCASTERS`, the ten steps,
  `read_schema_version`, `_open_intent_for` and `migrate_snapshot`, which
  reads that namespace's `UPCASTERS` when it is called. Every refusal of the
  schema it makes raises the facade module's `SnapshotSchemaError` itself,
  the class a host catches. It is checked against the module and the pin on
  every input (`test_snapshot_decoder_parity.py`).
- The chain is written once in the crate (`crates/protocore/src/contracts/snapshot/`)
  over the trait `Payload`: every operation is one expression of the pin
  (`dict.get`, `dict(x)`, `{**d, **x}`, `{**x, k: v}`, `setdefault`,
  `isinstance`, `==`/`!=` with the payload value on the left, `bool()`,
  `str()`, `.encode()`), so key order is the pin's by construction.
  - `JsonPayload` (crate): `serde_json::Value` with `preserve_order` and
    `float_roundtrip`; `migrate_snapshot(Value)`, `read_json_schema_version`.
    Equality and truth are Python's on the values `json.loads` gives
    (`1 == 1.0 == True`); `str()` of a scalar is Python's (float `repr`
    included), of a container Python's `repr` for ASCII text.
  - `PyPayload` (binding, `crates/protocore-py/src/bind/snapshot/payload.rs`):
    the host's own objects read in place. A value a step does not rebuild is
    handed on as the same object (`out[k] is payload[k]` for a current
    payload, an untouched message or block keeps its identity), as in the pin.
- `UpcasterRegistry` is a native class whose steps are the crate's built-in
  steps or any Python callable; its table is read on every step and no borrow
  is held while a step runs, so a step may register another (as in the pin).
  `_steps` gives a copy of the table (built-in steps as the module's
  `_vN_to_vM` functions) and `_current_version` the version.
- `migrate_snapshot` reads the facade module's `UPCASTERS` when it is
  called (the pin's global lookup), so a replaced `UPCASTERS` is used; a
  registry that is not the native class is called through its `upgrade`.

## Checks

| What | Where |
|---|---|
| golden `snapshot` (1 544 cases: 148 corpus payloads as they are; 65 engine snapshots each brought back to the real shape of every version 1–10 and stamped with every older version; 31 hand-written edge cases), compared by SHA-256 of the pin's compact JSON (values and key order) or by the refusal's message | `export/gate/golden_cases/snapshot.py --check` (gate.d), `crates/protocore/tests/golden_snapshot.rs` (crate), `crates/protocore-py/tests/test_snapshot_chain.py` (wheel) |
| the corpus: `export/gate/capture_snapshots.py` runs the pin's 98 test files that name `snapshot` on the reference and records every `QueryEngine.snapshot()` and every input of the build's own chain; one engine snapshot per shape is kept (smallest), every chain input is kept | `capture_snapshots.py --check` (gate.d) checks it is well formed |
| round trip of a current snapshot by value, key order and (wheel) identity of values | `golden_snapshot.rs`, `test_snapshot_chain.py` |
| the installed `snapshot.py` passes the host's purity check (Daedalus's `import_is_pure`, copied verbatim), is the pin's file, and loads in `python -I -S -B` without the package, answering every stored version and refusal as the pin does | `crates/protocore-py/tests/test_snapshot_decoder_purity.py` |
| one behaviour: every golden chain case and every golden `resume_snapshot` engine snapshot at every version, stamped and damaged (2 020 inputs) through the module's `migrate_snapshot`, the extension's and the installed pin's, by SHA-256 or refusal; the same resume inputs through `resume_from_snapshot` on the wheel and the pin; every refusal the module's `SnapshotSchemaError` itself | `crates/protocore-py/tests/test_snapshot_decoder_parity.py` |
| host values JSON cannot carry (an `IntEnum` version, ints past 64 bits, `dict` subclasses, non-`str` keys, Python steps, a parked id UTF-8 cannot encode, values with a raising `__eq__`, objects with their own `__str__`) against the pin's module loaded side by side | `test_snapshot_chain.py` |

Cost (`export/gate/snapshots/bench_snapshot.py`, 3 000 messages, 1 in 3 a
tool result, cores 2-5, medians of 21): `migrate_snapshot` of a current
payload 0.001 ms on both; of a version-10 payload 1.15 ms on the wheel,
1.18 ms on the pin; of a versionless one 2.2 ms against 2.4 ms. The pin's
`engine.snapshot()` takes 18.7 ms there, and `[m.model_dump(mode="json")
for m in history]` alone takes the same: writing a snapshot is the history's
serialisation (the messages, types area; the payload, resume area), not this
area's chain.

## Where it stops

- `tests/unit/runtime/test_pending_interrupt.py` (30 nodes) builds
  `PendingInterrupt` at import, so all its nodes wait for the Python objects
  of `contracts.interrupt` (`waits_on = ["contracts-core"]`). Its seven
  `migrate_snapshot` cases are in the golden corpus and pass there.
- Differences from the pin: none in `protocore.contracts.snapshot`, which
  is the pin's file. The extension's own chain (`protocore._rs.contracts.snapshot`,
  not a name of the pin) differs where a value is outside what a chain hands it:
  - a built-in step called directly with a value that is not a `dict` raises
    `TypeError` ("a snapshot upcaster reads a dict, got …"); the pin's steps
    accept any mapping through `dict()`/`**`. In a chain a step only ever
    sees a `dict`.
  - a `dict` or `list` subclass is read through the C API: an overridden
    `get`, `items` or `__iter__` is not called.
  - `UpcasterRegistry(current_version)` and `register(from_version, …)`
    take an integer that fits 64 bits (`TypeError`/`OverflowError`
    otherwise); the pin stores any object and compares later.
  - `UPCASTERS._steps` is a copy: writing into it does not change the chain.
  - On `serde_json::Value` (crate only): an integer past `u64` parses as a
    float and is refused as "not an integer" where the pin refuses it as too
    new or too low (`edge:version_huge*` in the golden test); and `str()` of
    a container holding non-ASCII text is refused (`SnapshotError::Unrenderable`)
    rather than guessing Python's notion of printable. The binding gives the
    pin's answer in both cases.

## Files

Every file this area owns matches a pattern of `export/owners.d/snapshot.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/snapshot.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/snapshot.toml`, `export/gate/log_messages.d/snapshot.toml`,
`export/gate/gate.d/snapshot.toml` (its checks) and `export/facade/native.d/snapshot.toml` (the
modules the facade keeps as the pin's file).
