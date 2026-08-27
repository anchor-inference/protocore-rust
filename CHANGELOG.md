# Changelog

## Unreleased

### Scaffold

- Local repository created as a translation of `protocore-community` at
  `c326b1a` (package `2.0.0a3`).
- Workspace layout: `crates/protocore` (pure Rust), `crates/protocore-py`
  (PyO3 `protocore._native`), `python/protocore` (import facade).
- Export map of 116 community source files, RuntimeConstants catalog of
  524 fields, and the replay helpers under `export/scripts/`.
- GIL-free inner loop is a feature of the mirror: `crates/protocore`
  must not depend on PyO3; Python Protocol adapters are an opt-in
  compatibility lane; in-memory adapters are native, not Python shims.
- Remaining GIL sites are inventoried in `docs/native.md`. Eliminated in
  the crate: history as a native vec (Python proxy), native prompt
  render, native loop logging, `drive()` so a Python host need not
  iterate events. Unavoidable: import / construct / append / read-after.
- Toolchain pin is Rust 1.98.0 (current stable) and edition 2024. The
  previous 1.82 / edition 2021 pin was a conservative starting value,
  not a crate ceiling.
- Workspace crates are current (PyO3 0.29.2, maturin 1.15). Native
  `constants` and `json_utils` export through the extension. RuntimeConstants
  is generated from the 524-field catalog. Community unit tests for json
  utils, types serialization, run status, and `tests/unit/contracts/`
  pass on the isolated wheel.

### The runtime a turn stands on

- The collaborators the turn loop reaches for are native: the loop guard,
  result eviction, the skill catalogue, cache-breakpoint placement, the
  tree-wide delegation budget, the narration scan, the provider delta bridge,
  the run-level obligations, the cumulative work ledger, the forced read-back
  gate, the large-file convergence driver, the result split, spans, the
  compaction checkpoint, instruction-file activation, typed hooks and the glue
  that runs them inside a turn.
- The turn loop's own decisions are native — block visibility, the
  provider-advance verdict, retry backoff, the finalization hint, the four
  outbound wire repairs, the run boundary and every question scoped to it —
  and so is the orchestration around them: `protocore.runtime.query` and
  `protocore.runtime.loop_strategies` are on the wheel with their facades.
- `json_utils` gained an encoder that writes the reference's own JSON bytes:
  sorted keys, compact separators and the ASCII escape, which is what a tool
  fingerprint is compared as.
- Frozen models compare by content, hash to match, and survive a defensive
  deep copy; a field typed as an enumeration reads back as that enumeration's
  member rather than as the text it serialises to.

### Everything the reference publishes

- The last eighteen modules landed. Native: the session approval widener, path
  protection, session branching, terminal-answer normalisation, the tool pool,
  the finalization contract and gate, the adaptive safety band, the read
  deduplication cache, background tasks, resilience, and the three memory
  verbs. Python by design: the hook dispatcher and its specs, the prompt
  template provider, and the tool decorator — each is the interpreter's own
  machinery rather than anything this translation has an opinion about.
- Every upstream module is importable from the wheel and matches the surface it
  publishes: `check_surface.py` reports 109 modules and no problems.
- The whole upstream suite is green: 2,960 passed, 16 deselected, nothing
  failed and nothing errored. Every deselection is a named source-shape
  exception answered by a substitute that reads what is installed.
- A caller reaches what the reference lets it reach: a turn's metadata edited
  through the transcript reaches the transcript, a frozen config admits the
  standard escape hatch, a dispatcher and an engine can be built without their
  collaborators, and a message can be copied with an update.
- The package barrel re-exports what the reference's does, and
  `python/protocore/__init__.py` says what the package is: the reference's
  README example runs against it unmodified with byte-identical output, and a
  snapshot written by either implementation resumes on the other and asks the
  model the same thing next turn.

### Every keyword a dump takes

- `model_dump` and `model_dump_json` answer to the keywords the reference
  answers to, and refuse the ones it refuses. `include` and `exclude` reach as
  far in as they are written — by name, by position, through `__all__`, as a
  set, a list, a tuple or a mapping — `exclude_none` drops a model field
  holding nothing while leaving a free-form mapping's entries alone,
  `exclude_defaults` measures each field against what it defaults to,
  `exclude_unset` answers out of what the caller supplied, and `by_alias` names
  the same fields because none of these models declares an alias.
  `model_dump_json` also takes `indent` and `ensure_ascii`. A keyword that is
  not one of the reference's is a `TypeError`, and so is a positional argument;
  before this every keyword was accepted and discarded, so a dump written to
  keep a field out emitted it.
- The filtering lives in one place: the models hand `compat.rs` the value they
  serialise and the record of what a caller supplied, and it decides what to
  delete. A model that writes out in full every time states its own defaults
  for the measurement; one whose bag lives as a Python mapping hands that over
  too, so a full bag is not read as an empty one.
- Constructors, validators and copies keep the record `exclude_unset` answers
  out of, nested models included. A value the runtime assembled for itself has
  no caller and no record, and says so rather than answering with every field.
- A verification model's `model_dump_json` writes its fields in the order the
  model declares them. It used to write the ordered encoding that a digest is
  compared as, which is still what the digest and the repr are built from.
- `export/analysis/dump_matrix.py` is the two-sided check: every model against
  every keyword, printed in one stable form, run under both implementations and
  diffed.
