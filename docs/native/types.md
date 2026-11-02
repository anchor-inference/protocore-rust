# Native port: area `types`

The binding's types: model base, Pydantic emulation, catalog, dataclass emulation, the Python objects of the contracts.

Written by this area only (`export/OWNERS.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- The first translated contract is `contracts.tool_roles`, because the test
  tree builds a role map when `tests/unit/runtime` is collected:
  - `protocore::contracts::tool_roles` is the whole module in Rust: `ToolRole`,
    `ToolArgumentSlot`, the five role sets, `ToolRoleMap` (`declare`,
    `with_tool`, `roles_of`, `has_role`, `has_any_role`, `names_with`,
    `sole_name`, `aliases`) and `narrow_tool_capabilities`;
  - the binding (`crates/protocore-py/src/types/tool_roles.rs`) exports
    `ToolRoleMap`, `EMPTY_TOOL_ROLE_MAP` and `narrow_tool_capabilities`. The
    map takes and returns members of the facade's own `ToolRole` and
    `ToolArgumentSlot` (Python `StrEnum`s copied from the pin); `roles` and
    `argument_aliases` are read-only mappings; it is equal by content and
    unhashable, like the pin's frozen dataclass;
  - `crates/protocore-py/tests/test_tool_roles.py` asks it the same questions
    as the pin's own module, loaded from the pinned checkout.

  Where this stops, and the types area takes over: the map is a pyclass, not a
  dataclass — `dataclasses.fields`, `dataclasses.replace` and
  `dataclasses.is_dataclass` do not see it (the dataclass emulation is the
  types area's); a role or slot that is not a member of the enumerations is
  refused with `ValueError` where the pin would store it; the five role sets
  (`WORKSPACE_MUTATION_ROLES`, …) are Rust constants but still stand-ins in
  the facade, since a frozenset of the facade's enum members cannot be built
  while the extension loads; and `_freeze_roles` / `_freeze_aliases` stay
  stand-ins (private helpers of the pin).

- The model base is in the binding's `types/`, at the pin, with no concrete
  model of the package on it yet:
  - `types/model_catalog.rs` declares every Pydantic model of the pin (110,
    `LoopConstants` included: fields in `model_fields` order, required or
    not, descriptions, constraint objects, the annotation and default as the
    class body writes them, and the schema as `model_json_schema()` writes it,
    or the error it raises), every enumeration's schema, and every class's
    `__annotations__`. `export/scripts/gen_model_meta.py` reads it off the
    pinned checkout with Pydantic itself, in an interpreter built from the
    gate's lock; the gate runs its `--check`;
  - `types/model_meta.rs` answers from the catalog what a model class answers
    without an instance (`model_fields`, `model_json_schema`, `__repr__`,
    `__reduce__`, reading a dump back as the declared types) and writes the
    pin's `__annotations__` onto every class the extension registers;
  - `types/pydantic.rs` is the Pydantic emulation of an instance:
    `ValidationError`s, `model_dump` / `model_dump_json` with the reference's
    keywords, `model_fields_set`, copying with `update=`;
  - `types/model.rs` (`frozen_py_model!`) puts the three together over a Rust
    data type with serde: construction, `model_validate`, attribute reads,
    frozen assignment, equality, hashing, `model_copy`.

  `crates/protocore-py/tests/test_model_base.py` checks the catalog against
  the pin's classes model by model (schemas, field declarations, annotations)
  and the base through `_rs._ModelProbe`, the base applied to the declaration
  of `ToolCallRecord` under a private name. Where this stops: a model of the
  package (`LoopConstants` for rc, the contract models for their areas) is
  built by its area on this base — its Rust type in `crates/protocore` at the
  module's path, so the base finds its declarations by type, its field
  validators, and its name in `export/facade/native.d/`; a dataclass of the pin
  is not a model and has no base here yet (`types/dataclass.rs` is empty);
  constraints in the catalog are reported, not enforced — a model enforces
  them in its own deserialisation.

## Files

Every file this area owns is listed under `[areas.types]` in `export/OWNERS.toml`.
Its gate fragments: `export/gate/subsets.d/types.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/types.toml`, `export/gate/log_messages.d/types.toml`,
`export/gate/gate.d/types.toml` (its checks) and `export/facade/native.d/types.toml` (the
names the extension builds for its modules).
