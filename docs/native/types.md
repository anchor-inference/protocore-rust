# Native port: area `types`

The binding's types: model base, Pydantic emulation, catalog, dataclass emulation, the Python objects of the contracts.

Written by this area only (`export/owners.d/types.toml`); the shared index is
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
  refused with `ValueError` where the pin would store it; `copy.deepcopy` and
  `pickle` work on the native map and raise `TypeError` on the pin's (its
  fields are `mappingproxy` objects), and no test rests on either; the five role sets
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
    data type with serde: construction, `model_validate`,
    `model_validate_json`, frozen assignment, equality, hashing, `model_copy`.
    Its module documentation is the reference for an area building a model:
    - field reads come from the instance `__dict__` (written on the first
      read, or when `model_copy`/`model_validate` build the instance), so a
      read costs what it costs on Pydantic;
    - `host = [...]` names fields serde cannot hold (a callable, an arbitrary
      object): kept as Python objects, defaulted from the catalog, left out of
      dumps when the catalog says `exclude=True`;
    - `validate = fn` is the model's own checks (Pydantic's validators):
      constructors run it, `model_copy` does not, and `model_copy` takes a
      value of the wrong type the way Pydantic v2 does (Python reads the
      value given; the Rust value keeps the previous one);
    - `extends = Parent` makes the class a subclass of another model's
      class (one level), so `issubclass(GroupInvariant, _Invariant)` holds;
    - `hooks = T` (`ModelHooks`) is what a model answers for itself: a value
      prepared for the constructor (an instance of a Python subclass built from
      validated values), the answer for an input the native reading refused,
      its own JSON dump, and what a Python subclass is (by default: the
      subclass's own fields, see below). Every model raises Pydantic's
      `frozen_instance` error (titled with the instance's class, `loc` the
      field, `input` the value) and refuses positional arguments as
      `BaseModel.__init__` does; `model_fields_set` reads the record of what
      the caller supplied.

  `crates/protocore-py/tests/test_model_base.py` checks the catalog against
  the pin's classes model by model (schemas, field declarations, annotations)
  and the base through private probes: `_rs._ModelProbe` (`ToolCallRecord`),
  `_rs._LoopConstantsProbe` (262 fields), `_rs._InvariantProbe` and
  `_rs._GroupInvariantProbe` (a callable host field, a validator, a
  subclass), each against the pin's class. Where this stops: a model of the
  package (`LoopConstants` for rc, the contract models for their areas) is
  built by its area on this base — its Rust type in `crates/protocore` at the
  module's path, so the base finds its declarations by type, its field
  validators, and its name in `export/facade/native.d/`;
  constraints in the catalog are reported, not enforced — a model enforces
  them in its own deserialisation.

## Since the model base

What the base does now, beyond the description above (which it keeps):

- **The Python objects of the contracts** (`types/contracts/`): every model
  and function of `contracts.interrupt`; `contracts.types` (every model,
  `message_image_refs`, `message_tool_images`, `synthetic_recovery_origin`,
  `_utcnow`); `contracts.llm` (`ProviderFailure`, `LLMObservabilityContext`,
  `LLMRequest`, `LLMResponse`, `LLMResponseUsage`, `LLMStreamEvent`,
  `ProviderDelta`, `VisionSupport`, `CacheBreakpoint`, `vision_support_of`,
  the three reason sets); and the text and integer constants of every
  contract module (`types/contracts/constants.rs`).
- **Dataclasses.** The catalog records every dataclass of the pin (113):
  parameters, fields with their flags, and each default or factory as the
  expression the class states, read in the module's namespace on first use;
  the generator fails on a default it cannot state. Every native class of
  that name and module gets `__dataclass_fields__` (built on first access)
  and `__dataclass_params__`. `native_dataclass!` is a frozen, slotted
  dataclass of the pin as a native class (`PendingInterrupt`).
- **Fields are the instance's.** A field's value in the instance dictionary
  is the model's value, as Pydantic's `__dict__` is: a container changed in
  place, or a nested model whose container was, is what dumps, comparisons
  and copies read. To keep the fast path, a field whose value could change
  in place (a container, a model, a tuple holding one) enters the dictionary
  only when it is first asked for; until then the Rust value (behind an
  `Arc` copies share) is the truth. An instance is filled on its first read.
- **Nested models** read back as instances of the extension's classes (a
  union alias of models, as the member its `kind` literal names); a dump
  keeps dictionaries.
- **Keywords of `frozen_py_model!`, all optional and additive:**
  `load = fn` (read a document without serde's map), `mutable = true` (a
  model without `frozen=True`: assignment as Pydantic takes it, unhashable,
  `RunState`), `mirror = [...]` (fields whose given models are held as
  given, so `LLMRequest.messages` reads back the caller's messages).
  `model_pydantic_schema!(PyX)` lets a Pydantic model declare a field of a
  native model's type; `PyX::wrap(py, value)` hands a crate value to Python.
- **Python subclasses with fields** (`model/subclass.py`): a subclass's own
  fields are validated by a Pydantic model of just those fields, held in the
  instance dictionary and recorded in `model_fields_set`; dumps,
  `model_fields`, `model_json_schema` and `model_construct` put them after
  the native ones. Equality, the hash and every copy are the base's and read
  the whole dictionary, so they cover a subclass's fields too.
- **Equality, hash and copies as Pydantic's.** `==` needs the same class
  (a subclass instance is never equal to a base one) and compares every
  field's object. The hash of a frozen model is the hash of its fields'
  values as one tuple: a model with a `dict` field (`Message`,
  `ToolResultBlock`) raises `TypeError: unhashable type: 'dict'`. `copy.copy`,
  `copy.deepcopy` and `model_copy` make an instance of the instance's own
  class; `model_copy()` and `copy.copy` are shallow (the copy holds the same
  objects), `model_copy(deep=True)` and `copy.deepcopy` copy every field.
- **Dump keywords on every model.** `exclude_unset`, `exclude_defaults`,
  `exclude_none`, `include` and `exclude` reach the fields of blocks and of
  `Message`, nested ones included, by the record each nested model kept of
  what it was given; a block's `kind` sits at its default; a computed field
  (`Message.origin`) is reached only by the selections and `exclude_none`. A
  python-mode dump reads a block of a union as its model declares it (`kind`
  as the enumeration's member).
- **Nested instances are kept.** `Message.content_blocks` holds the block
  objects it was given (as a tuple), so a subclass instance in a message is
  that instance, and `LLMRequest.messages` the caller's messages.
- **`model_construct`** builds an instance of the class it is called on
  without the model's checks; `_fields_set` names `model_fields_set`.
- A deep copy deep-copies the Python objects a model holds for fields serde
  cannot hold; bytes travel as standard base64; the fields the reference
  keeps finite refuse a non-finite float; `model_validate_json` reads `NaN`
  and `Infinity` as Pydantic's reader does.
- `crates/protocore-py/tests/test_types_parity.py` asks the pin and the wheel
  the same questions (`test_types_parity_probe.py`: the dump keywords on
  eight models, copies, hashes, `model_construct`, two subclasses with fields
  written as plain Pydantic subclasses of the pin's models) and requires the
  same answers.

Refused loudly where the pin answers (a `TypeError` that names the call):

- `model_construct` without a required field, or with a value its field's
  Rust type cannot hold: the pin builds an instance missing the attribute or
  holding the value unread; a native model has no Rust value to build.
- `model_construct` with a value the field would hold as something else (a
  stamp given as text): the pin stores the text and dumps it as text, a
  native model would dump the `datetime`, so the call says so instead.

Not done here: validation errors are one `value_error` with serde's message,
not Pydantic's typed list (`errors()`); `FieldInfo` carries no
`json_schema_extra`; constraints are reported, not enforced, by the base;
`vars(instance)` shows only the fields asked for so far (equality, hashing
and copies fill it first).

## Files

Every file this area owns matches a pattern of `export/owners.d/types.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/types.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/types.toml`, `export/gate/log_messages.d/types.toml`,
`export/gate/gate.d/types.toml` (its checks) and `export/facade/native.d/types.toml` (the
names the extension builds for its modules).
