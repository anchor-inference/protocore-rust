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
- **What a model takes as input** (`types/model_input.rs`). A model is
  validated from a mapping (a `dict`, or any `collections.abc.Mapping`) or an
  instance of the class called, as Pydantic does; serde alone would read a
  list or a tuple field by field. So `model_validate` and `model_validate_json`
  refuse everything else before serde sees it: `ValidationError`, type
  `model_type`, location `()`, the input handed back as itself, the message
  Pydantic gives (`Input should be a valid dictionary or instance of
  <Class>`; `Input should be an object` for JSON text), the class called in
  the title and in `ctx['class_name']`. An instance of another model, or of
  a parent of the class called, is refused too. Under the top, every field
  the catalog's annotations declare as a model gets the same check, whatever
  holds it: the model itself, `X | None`, the items of a `list` / `tuple` /
  `Sequence`, the values of a `dict[str, X]`, and a union of models
  (`ContentBlock`, `TextBlock | ImageRefBlock`), for which Pydantic reports
  one error per member, located by the member's name. The check runs in
  `model_validate`, `model_validate_json` and the constructor. One error
  lists every such refusal of the input, in the order the fields are
  declared; an error of another kind in the same input (a missing field, a
  wrong scalar) is reported once these are fixed, as it is for every other
  error of the base. A constructor is not handed its class, so an error
  raised by a Python subclass's constructor carries the native class's name
  as its title. The refusals of a canonical-object field and of a non-finite
  float under a bound are titled with the class called by `model_validate` and
  `model_validate_json` (`model_input::TitleGuard`, held while the input is
  read), and by the constructor of the native class itself; only a Python
  subclass's constructor still names the native class there
  (`crates/protocore-py/tests/test_types_error_title.py`). `ConstantGroup` is a hand-written class of the rc area; it
  makes the same two calls (`require_mapping`, `check_nested`) before its own
  reading.
- **A `bytes` field read back** from the dump (`as_annotated`) decodes standard
  base64, and a body that starts with `base64:` decodes what follows: the
  pin writes `WorkspaceUnit.content` so.
- **Private attributes** (`private = [("_name", factory), ...]`, optional and
  additive). Each name is a `PrivateAttr` of the pin's class; the factory is
  a `fn(Python) -> PyResult<Py<PyAny>>` that makes the default of a new
  instance (`model::empty_dict` for `default_factory=dict`), so every
  instance holds objects of its own, whether it is made by the constructor,
  `model_validate`, `model_validate_json`, `model_construct`, a copy or
  unpickling. The values live in one dictionary, `__pydantic_private__`
  (`None` on a model that declares none), never in `__dict__`, a dump,
  `model_fields` or `model_fields_set`. Reading and assigning a declared
  name works on a frozen model too; deleting one removes it (reading it
  again is an `AttributeError`). `==` compares the dictionaries as well as
  the fields; `hash` does not read them. `model_copy()` and `copy.copy` copy
  the dictionary one level deep (the values are shared), `model_copy(deep=True)` and
  `copy.deepcopy` copy it wholly, sharing the `memo`; `__getstate__` and
  pickle carry it under `__pydantic_private__`.
- **Other underscore attributes.** A name with a leading underscore that is no
  declared private attribute is an ordinary attribute of the instance, as in
  Pydantic, on a frozen model too: assigning it puts it in `__dict__` (every
  field is written there first), reading finds it there, and a mutable model
  can delete it (`AttributeError` when absent; a frozen model refuses with
  `frozen_instance`). It is no field: dumps, `model_fields_set`, iteration,
  `==` and `hash` leave it out, and copies, deep copies and pickle carry it
  (`__dict__`).
- **Frozen JSON fields** (`frozen_json = ["payload", ...]`, optional and
  additive). The pin's `freeze_json` validators make a `dict` field a
  `MappingProxyType` over frozen values and a `list` a `tuple`, recursively; the
  field then cannot be pickled or deep-copied (`TypeError: cannot pickle
  'mappingproxy' object`), while a dump thaws it back. A field named here
  holds `freeze_json(value)` in the instance wherever the model makes the
  value Python reads: construction, `model_validate`, `model_validate_json`, a
  copy, the first read. The Rust value keeps the thawed data, so `==`, `hash`
  and dumps read that. `model_construct` and `model_copy(update=...)` validate
  nothing in Pydantic and so freeze nothing here: they hold what they are given,
  and a field left to its default in `model_construct` holds an ordinary
  `dict`. A mapping view is accepted wherever a mapping is. A tuple inside the
  data comes back from the Rust value as a tuple of frozen values (the pin's
  `freeze_json` leaves a tuple as it is, so a list inside it stays a list).
- **Fields with a serialiser** (`serialized = ["content", ...]`, optional and
  additive). Pydantic never measures a field with a `field_serializer`
  against its default, so `model_dump(exclude_defaults=True)` keeps it, on the
  model and in every model that holds one (`WorkspaceHit.unit`). The model names
  such fields; the class registers them by model name when it is made
  (`__protocore_serialized__` lists them), and the dump planner consults that
  at every depth. Fields that a Python subclass's serialiser covers are still
  found the way they were, at the top.
- **Assignment to a property** of a mutable model finds the class's property
  by name, as Pydantic does: the setter runs, and a property without one
  (`model_fields_set`, `model_extra`, a read-only property of a Python
  subclass) is `AttributeError: property 'x' of 'T' object has no setter`,
  where a name that is no field and no property stays a `ValueError`.
- **`inf`, `-inf` and `nan` in a float field** (`types/model_non_finite.rs`). No
  field of the pin sets `allow_inf_nan`, so Pydantic's `float` takes all three
  unless a constraint judges them. The base reads the `Gt` / `Ge` / `Lt` /
  `Le` bounds of every `float` and `float | None` field off the catalog, checks
  them in the order the float validator does (`le`, `lt`, `ge`, `gt`; `nan`
  meets none) and raises Pydantic's error (`greater_than`, `less_than_equal`,
  ...); a value they accept is held as the caller gave it (the host keeps the
  object, so reads, copies and dumps give it back) while the document carries
  a finite stand-in (the largest float for an infinity, zero for `nan`), so
  the Rust value is a number. One inside a container (`dict[str, Any]`, a list
  of floats) is met too: the document carries `null` (`Any`) or the nearest
  `f32` and the instance holds the caller's container. `LoopConstants` puts the largest float
  in its document for an infinity so the relationships between its fields
  (`stall < idle`) are judged as for the real value.
- **Class attributes of a native dataclass's fields.** A class made by the
  dataclass macro has, for each field, a data descriptor (`FieldDescriptor`,
  repr `<member 'x' of 'C' objects>`): reading it from an instance gives the
  instance's value; reading it from the class gives the descriptor itself for
  a `slots=True` class (the pin has a member descriptor there) and the field's
  default, or `AttributeError` for a field with a factory or without a default,
  for a class without slots. A name the class already defines is left alone.
- **Frozen dataclasses refuse assignment and deletion as the class does.** A
  field is always `FrozenInstanceError`; any other name is `FrozenInstanceError`
  on a dataclass declared without slots (the generated method's
  `type(self) is cls` test passes) and the `TypeError` of its `super()` call on
  a `slots=True` one (`DataclassSpec.slots`, read from the pin by
  `gen_model_meta.py`).
- **`tool_roles` constants.** `WORKSPACE_MUTATION_ROLES`, `BYTE_PRODUCING_ROLES`,
  `WORKSPACE_INSPECTION_ROLES`, `REPEAT_SAFE_ROLES` and `STATE_CHANGING_ROLES`
  are `frozenset`s of the facade's `ToolRole` members, made from the crate's
  constants on first access (the enumeration is defined by the module that
  imports them); `_freeze_roles` and `_freeze_aliases` build the read-only
  mappings the pin's helpers do.
- **Python subclasses with fields** (`model/subclass.py`): a subclass's own
  fields are validated by a Pydantic model of just those fields, held in the
  instance dictionary and recorded in `model_fields_set`; dumps,
  `model_fields`, `model_json_schema` and `model_construct` put them after
  the native ones (and before the computed ones in a dump). Equality, the
  hash and every copy are the base's and read the whole dictionary, so they
  cover a subclass's fields too. The subclass's `@field_validator`,
  `@model_validator` (and version 1 `@validator`), `@computed_field` and
  `@model_serializer` run as Pydantic runs them, collected by Pydantic's own
  `DecoratorInfos`; `@root_validator` and `@validator(each_item=True)` are
  refused when the class is made. A subclass's own `@model_serializer`
  replaces the parent's (`Message`, `ToolResultBlock`, `ToolResultImage`,
  `TextBlock` declare one): it is called first, and its handler writes every
  field the options keep. The `info` a validator is handed is a
  `ValidationInfo` with Pydantic's `mode`, `context` (of `model_validate`
  and `model_validate_json`), `field_name`, `data` and `config` (Pydantic's
  core configuration of the class); before a field's type is read, `data` is
  known only while no field before it was given, and reading it otherwise
  raises `UnbuiltError`. A serializer's `info` is a `SerializationInfo` with
  every attribute of Pydantic's (a model serializer's has no `field_name`).
  The refusal of a subclass's constructor names the subclass. The keyword
  options of `model_validate` and `model_validate_json` the native fields are
  validated without (`strict`, `extra`, `from_attributes`, `by_alias`,
  `by_name`) are refused with a `TypeError`, as the native parent refuses
  them, unless the value asks for nothing (`None`; `False` for `strict` and
  `from_attributes`); `model_dump` and `model_dump_json` take every option
  of Pydantic's (`test_types_subclass_options.py`, every answer against the
  pin).
- **`model_config`** of every native model is the mapping the pin states
  (recorded from the pin by `gen_model_meta.py`); a subclass's is its
  parent's updated by its own, a mapping of its own, as Pydantic merges it.
- **The pin's field validators in a refusal** (`model/refusal.py`): every
  one, `before` (`BEFORE`) and `after` (`AFTER`, 22 fields of 15 models), runs
  in the mirror as the crate's own check, so a value of the right type that a
  validator refuses (a padded identifier, a media type, a cap) is a line on
  its field, beside the lines of the other fields.
- **Inside a Pydantic model** (`model/pydantic_protocol.py`): a field of a
  host model typed with a native class has a core schema with the class's
  Pydantic reference, dumps through the instance's `model_dump` with the
  options of the host's dump (`include`/`exclude` of the field, `mode`,
  `by_alias`, `exclude_*`, `round_trip`, `context`), and writes its schema
  into the generator's `$defs` under the reference Pydantic gives each class
  it names. The class carries `__pydantic_serializer__`, so a value in an
  `Any` field serialises. `model_json_schema` takes `mode` (the catalog holds
  the pin's schema of a dump where it differs) and `ref_template`. `__dict__`
  (`vars()`) hands every field in declaration order.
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
- **A non-finite float in a field that holds data.** A document is JSON and
  has no `NaN`, so the base keeps what the reference keeps:
  - a `float` field (and a mutable model's, after an assignment or a read)
    holds the number it was given, and a dump writes it as the reference does
    (`inf` as `inf` in `model_dump`, `null` in `model_dump_json`); the
    document carries the nearest finite number;
  - a `dict[str, Any]` or a list of floats holds the caller's container;
    the document carries `null` (an `Any`) or the nearest `f32` (floats);
  - `RequirementsManifest.requirements` and `EvidenceRecord.metadata` are
    read as the reference reads them (`types/model_json_object.rs`): through
    `json.dumps(..., sort_keys=True, allow_nan=False)` and back, so a
    `NaN`, a set, bytes or an object is a `ValidationError` of the same
    type, count and place, from a constructor, `model_validate` and
    `model_validate_json` alike, and a number used as a key becomes its text;
  - the five fields the reference refuses a non-finite float in
    (`ToolResultImage.metadata`, `ToolResultBlock.metadata`,
    `Message.metadata`, `ToolResult.ui_payload`, `Event.payload`) judge the
    field's type first (`dict_type`, `string_type` at `(field, key, "[key]")`),
    then walk the way the reference does (a stack: the last child of a
    container is met first and named in the message).
  The matrix is `test_types_container_non_finite.py`.
- **`del instance.field` on a mutable native model** (`RunState`,
  `RetryBudgetState`, `AttemptLedger`), as Pydantic's. The name leaves the
  instance dictionary and `model_fields_set` keeps it. The instance remembers the
  deletion (the record of assignments, `Assigned::deleted`), the Rust value keeps
  its field: a read says `'T' object has no attribute 'f'` (and the property or
  method that needed it raises what it raised), `getattr(m, 'f', d)` gives `d`,
  `model_dump` and `model_dump_json` leave it out (it is added to `exclude`, a set
  or a mapping), `repr`, `str`, iteration and `vars()` do not show it, `==`
  compares what is left, `copy`, `deepcopy`, `model_copy` and `pickle` carry the
  deletion, and an assignment or `model_copy(update={"f": ...})` puts the field
  back. A second `del` is an `AttributeError`, as is a name that is no field. The
  matrix is `test_types_mutable_delete.py`.
- **Pickle by state, as Pydantic's.** `__getstate__` is Pydantic's
  (`__dict__`, `__pydantic_extra__`, `__pydantic_fields_set__`,
  `__pydantic_private__`); `__reduce__` puts away that state, the Rust
  value's document and the record of what the caller supplied, and
  `_protocore_restore` reads it back as an instance of the same class,
  unvalidated: the field objects come back as they were (a Python subclass
  of a block inside a message stays that subclass, a subclass's own fields
  included), `model_fields_set` and `exclude_unset` say what they said, and
  the result is `==` to the original. Every pickle protocol (0 to 5).
- **Iteration and the rest of `BaseModel`'s surface.** `iter(m)` and
  `dict(m)` are the `(name, value)` pairs of the instance dictionary,
  declared fields first; `model_extra` is `None` (no model here allows
  extras); `del m.field` on a frozen model is Pydantic's `frozen_instance`
  error; `repr` and `str` name the instance's own class and put a Python
  subclass's fields after the parent's and the computed fields
  (`Message.origin`) last.
- **Computed fields.** The pin's only one is `Message.origin`
  (`COMPUTED_FIELDS` in `model_meta.rs`, held to the pin by
  `test_the_computed_fields_the_base_knows_are_the_pin_s`). `round_trip=True`
  and `exclude_computed_fields=True` leave it out at every level (a message
  inside an `LLMRequest` too). A key of the input that is no field (an
  `origin` read back from a dump) is not in `model_fields_set`.
- **A model read out of a field of another says what was supplied for it.**
  `Message.model_validate({"role": "user", "content_blocks": [{"kind":
  "tool_result", "tool_call_id": "c", "content": "x"}]}).content_blocks[0]
  .model_fields_set` is `{"kind", "tool_call_id", "content"}`, as the pin has
  it, not the fields the Rust value writes for the block (`canonical_ref`,
  `canonical_content`, `path`, `is_error`, `images`, `metadata`). A model made
  of a document keeps the record of what its caller supplied
  (`GivenFields`); a model made as a field of another (the blocks of a
  message, the messages and tools of a request, the images of a result, the
  records of a ledger) is read out of the outer model's Rust value, so its
  record is the outer one's, at its place (`GivenFields::redirect_under`, set
  when the outer model hands the field out, `model_fields::nest_records`):
  `exclude_unset` and `model_fields_set` of it say what they say on the pin,
  through `model_validate`, keywords, JSON, `model_copy`, `deepcopy`, a pickle.
  A block the caller handed over as an object keeps its own record. The probe
  walks every model of the package that holds another model (276 cases) and
  every kind of block in a message, a request and a response (169 more); a
  pickle of a model outside the base names only the fields set. Test:
  `test_types_nested_fields_set.py`.
- **Selections the pin refuses.** An `include`/`exclude` index counted from
  the end (`-1`) on a field the pin declares as the abstract `Sequence[...]`
  (`Message.content_blocks`, `LLMRequest.messages`, `LLMRequest.tools`)
  raises Pydantic's `PydanticSerializationError`, worded as the pin words it
  for `model_dump` and `model_dump_json`.
- **`model_construct` keeps a value of another type.** Text given for an
  enumeration field (`role="user"`) is held, read and dumped as that text, as
  Pydantic stores it unconverted.
- **`metadata` is a `dict[str, Any]`.** `Message.metadata` holds a copy of
  the caller's mapping with the caller's objects (bytes, a set, any object);
  a key that is not text is a `ValidationError`. A dump of a mirrored
  `dict[str, Any]` field (`Message.metadata`, `LLMRequest.extra`) holding
  more than JSON data is written by Pydantic itself (`TypeAdapter(Any)`):
  the objects as they are in python mode; bytes as UTF-8 text, a set as a
  list, an unknown object refused with `PydanticSerializationError` in JSON
  mode.
- **The first read of a mapping or a sequence field makes that field alone.**
  `m.metadata` or `m.content_blocks` on a message nothing has read puts that
  field into the instance dictionary and no other (the moment, the enumeration
  member and the reasoning fields are made when they are read), where it used
  to make every field the message has and keep the ones nobody can change. A
  host reading one key of the metadata of a long history pays for that field
  alone (`test_types_message_first_read.py`). Comparing a handed-out
  dictionary with the Rust value's map (`holds_map_exactly`) goes through the
  interpreter's accessors in the map's order, without a reference taken per
  key or value. A dictionary whose keys stand in another order is not equal:
  the order is data (a dump lists the keys as the dictionary does, as on the
  pin), so a key moved in place (`d["a"] = d.pop("a")`, `d.clear()` and
  `d.update(...)`) is a change the engine takes up, in the history, the
  snapshot and the request. A key that is not text, a text with no UTF-8 form
  or a value nested deeper than 24 is compared the general way, which also
  compares the order.
- **A change in place reaches the native side.** The instance dictionary is
  the truth for what a field has handed out. `message_image_refs`,
  `message_tool_images` and the token estimator read a message as it stands
  (`contracts/types.rs::current_message`): an instance nothing read has no
  dictionary and is its Rust value (no dictionary is made to find that out);
  otherwise the three fields that can hold a change are checked in place
  without building anything (`metadata` against the Rust value's map,
  `content_blocks` by whether a block can change at all, `reasoning_items`),
  and only a message actually changed is read back into a new allocation.
- `crates/protocore-py/tests/test_types_parity.py` asks the pin and the wheel
  the same questions (`test_types_parity_probe.py`: the dump
  keywords on eight models, copies, hashes, `model_construct`, two
  subclasses with fields written as plain Pydantic subclasses of the pin's
  models, iteration, `repr`, `round_trip`, deletion, the refused selections,
  every pickle protocol over records and nested subclasses, `metadata`
  values that are not data and changes in place) and requires the same
  answers. The probe checks where each side was imported from: the pin's
  answers must come from the pinned tree's own Pydantic models, the
  wheel's from the native classes, or it stops.

Refused loudly where the pin answers (a `TypeError` that names the call):

- `model_construct` without a required field, or with a value its field's
  Rust type cannot hold: the pin builds an instance missing the attribute or
  holding the value unread; a native model has no Rust value to build.
- `model_construct` with a value the field would hold as something else (a
  stamp given as text): the pin stores the text and dumps it as text, a
  native model would dump the `datetime`, so the call says so instead.
- `instance.__setstate__(state)`: a native instance is built whole, and
  pickle and the copies restore one whole rather than into an existing
  instance.
- The order of a field that was deleted and put back (`del m.f`, then `m.f = v`
  or `model_copy(update=)`): Pydantic's dictionary puts it last, so its dump and
  `repr` list it last; the wheel's dump keeps the declared order (the same
  fields and values, `==` unaffected).
- `include`/`exclude` reaching inside a mirrored `dict[str, Any]` field that
  holds more than JSON data (`include={"metadata": {"k"}}` with bytes in
  it): the selection would apply to the Rust value's dump only.

Not done here: validation errors are one `value_error` with serde's message,
not Pydantic's typed list (`errors()`); `FieldInfo` carries no
`json_schema_extra`; constraints are reported, not enforced, by the base;
`vars(instance)` shows only the fields asked for so far, in the order they
were asked for (equality, hashing, iteration, pickling and copies fill it
first); `model_computed_fields` is not published.

Where the base answers otherwise, quietly, and the matrix does not ask:

- A message nested in another model (`LLMRequest.messages`) is dumped from
  the outer model's Rust value, so a nested `metadata` holding more than
  JSON data dumps as its data (bytes as base64, a set as a list, an unknown
  object as `null`) where the pin dumps the objects.
- A model tells when it hands fields out (`types::model::on_handed_out`:
  the first read of an instance, and a field held back until it is asked
  for), and a message answers how it stands against a value a holder took
  it for (`message_standing`: `Fixed` when nothing it handed out can
  change, `Same`, or the value it stands for now). The engine's history
  uses both to take in a message changed in place
  ([`engine-surface.md`](engine-surface.md), "A message changed in place").
- The token estimator remembers a message by its allocation, as the pin
  remembers it by the object; a message changed in place after it was
  estimated is a new allocation to the native estimator and is estimated
  again, where the pin's cached entry answers the old number.

## How deep a text and a value nest

Three limits meet in a model, and the wheel keeps each where the pin has it.

- **A JSON text** is read by `pydantic_core.from_json` on the pin, which stops at 200
  levels (`json_invalid`, `recursion limit exceeded at line 1 column N`; the column is
  where the 202nd array or the leaf of the 201st object stands). The wheel reads a text with
  `serde_json` (128 levels) and, past it, with Python's reader; a text serde cannot read, or
  that holds an integer past 64 bits, is asked of `pydantic_core.from_json` first
  (`pydantic::refuse_deep_text`, which scans the bytes for the depth, strings left out, and
  asks only a text that is past 128), so every native model, `ConstantGroup` and a subclass
  refuse what the pin refuses with its words, as `str`, `bytes` and `bytearray`.
- **A field's own validator** (`Message.metadata`, a tool result block's `metadata`,
  `ToolResult.ui_payload`, `Event.payload`) refuses a value nested past 200 levels by
  name. It runs before the value is read into the document, so the 200 are counted from
  the field, as on the pin.
- **The document** a native model holds its fields in (`pydantic::DOCUMENT_DEPTH`) has 256
  containers, counted from the model: the depth to which the pin's JSON writer reaches. A
  value nested deeper is refused at construction (deviation 26 of
  [`../native.md`](../native.md)), except a mapping the model also holds as the caller's own
  object, which any depth is. Its dump (`mirrored` fields beyond the data) is made by
  Pydantic as a `dict[str, Any]`, so its depth and the name of its refusal are the pin's.

`test_types_json_nesting.py`, `test_types_nesting_limits.py` and `test_types_nesting_stack.py`
ask the pin, on the reference interpreter of each version, and the wheel.

## Pydantic's class-level names and the identity of a literal

`types/model_api.rs` and `types/model/pydantic_api.py` put on every native
model the names of `pydantic.BaseModel` the model base does not build:
`model_rebuild`, `model_computed_fields`, `model_post_init`,
`model_validate_strings`, `model_parametrized_name` and the version 1 names.
Where Pydantic's function only calls version 2 names (`dict`, `json`,
`parse_obj`, `parse_raw`, `parse_file`, `from_orm`, `construct`, `schema`,
`schema_json`, `validate`, `update_forward_refs`, `model_parametrized_name`,
`model_post_init`) the class holds that function itself, so the signature,
the `PydanticDeprecatedSince20` warning and its words are the installed
Pydantic's. `copy`, `model_validate_strings` and the `model_post_init` of a
model with private attributes (`AttemptLedger`: Pydantic's
`init_private_attributes`) are written in `pydantic_api.py`.
`model_computed_fields` is Pydantic's descriptor over one `ComputedFieldInfo`
per computed field (`Message.origin`), made once per class.

`model_rebuild()` answers `None` (a native class is complete);
`model_rebuild(force=True)` answers `True` and reads the class's
`model_fields` again: a `FieldInfo` whose `default` or `default_factory` a
caller assigned states another default than the catalog's, and that default
is put in for the field by every constructor of exactly that class
(`__init__`, `model_validate`, `model_validate_json`, `model_construct`) and
stated in its JSON schema, while `model_fields_set` stays what the caller
gave. A constructor of a class with no changed default pays one atomic read.
Setting the default back and rebuilding again takes the catalog's back.
A dump with `exclude_defaults=True` measures the class's own fields against
the rebuilt defaults (`model_api::rebuilt_defaults_for_dump`: each default
written into the instance's document and read back, so it is compared as
the field's dump writes it; `pydantic::with_rebuilt_defaults` hands them to
the dump's plan as `RebuiltDefaults`: `top` for the dumped class's own
fields, `nested` for the native models inside it). A model nested in the
dumped one is measured against the defaults the dumped class's schema was
made with, as Pydantic embeds a nested model's schema when the container is
made or rebuilt: `model_api::adopt` keeps, for each class it adopts the
defaults of (a rebuild with `force=True`, a subclass made), the changed
defaults of every native class at that moment (`VIEWS`), so a rebuild of the
nested class alone is not seen by a container made before it. A host field
(an object the crate cannot hold) has no JSON: it is compared as an object
with `model_api::class_default`, the default the dumped class states for it
(its own rebuilt default, else the catalog's), and the constructor fills it
in from the catalog's default (`PyFieldInfo::catalog_resolve`), never from
what was assigned to the native class's `FieldInfo` and not rebuilt.

A Python subclass holds a copy of each `FieldInfo` of its parent as it
stands when the class statement runs (`FieldInfo.__copy__`,
`model/subclass.py::_inherited_fields`), and the defaults those copies state
are the class's from then on (`model_api::inherit`): a subclass made after a
rebuild (or after an assignment not rebuilt yet) takes the new default, one
made before keeps the old one, and setting the parent back does not reach
either, as with Pydantic. A subclass of `LoopConstants` is a Pydantic model
made when its class statement runs, from its parent's fields as they stand
then; the extension class's own Pydantic model is made again after a
rebuild.

A `model_post_init` that a subclass, or a Python base of it, defines is
called as Pydantic calls it (`model/subclass.py`): on the instance the
constructor, `model_validate`, `model_validate_json`,
`model_validate_strings` and `model_construct` build, after the fields and
their validators and before the model's `after` validators, with the call's
`context` (`None` from the constructor and `model_construct`); not on an
instance `model_validate` hands back, nor on a copy or an unpickled
instance. Whether the class needs it is decided when it is made; a subclass
that defines none keeps the native constructors. `model_validate` and
`model_validate_json` of a native model take `context` and pass it nowhere:
no validator of a native model reads one. A subclass of `ConstantGroup`
that defines `model_post_init` is made, and its constructors, `model_copy`
and `copy.copy` return an object of the class called
(`registry.rs::of_class`, `subclass.py::install_group`).

A subclass with an `__init__` of its own (accepted deviation 25) runs its
body on a stand-in (`_Standin`, `model/subclass.py`) and is built by the call
of `super().__init__(**data)`. The native class gets an `__init__`
(`_install_init`, set when the first such class is made and taken off with the
last one; one comparison for a native constructor and for a class with none, so
`type.__call__` after `__new__` does nothing) which is the native model's `super().__init__`: it validates `data` with the class's constructor
(validators, native fields, own fields, `model_post_init`, the model's `after`
validators, in the pin's order), keeps the instance, and from then on the
stand-in forwards to it; `__new__` returns the instance, and the class's own
`__init__` is wrapped (`__protocore_init__` is the body) so the
`__init__` call of `type.__call__` after `__new__` does nothing.
`model_validate` and `model_validate_json` of a `dict` input run the same
path, then the model's `after` validators once more, as the pin's schema
does (the context reaches neither the body nor `model_post_init`).

The errors of a subclass: the fields' validators run first
(`before`, which keeps the lines of the ones that raised and takes those
fields out of the input), then the native class reads the native fields and
the subclass's own fields' model reads its own (`build`), and
`_refusal` puts the lines of the three in the order of the fields (the
native fields, the subclass's own, `extra_forbidden` and the like after
them), drops the `missing` line of a field a validator refused and gives
every `missing` line the whole input, as the pin's. A field omitted whose
default factory takes the validated data (`default_factory_takes_validated_data`)
gets `default_factory_not_called` when a line stands before it. Such a
factory, declared on the subclass's own field, reads the native fields'
values too (`_with_native_data`: the subclass's field model is made with a
factory that reads them from a context variable set for the call, and the
field states the factory the class declares). `ValidationInfo.data` of the
validators holds the fields that validated (`failed` leaves out one that was
given and refused). Test: `test_types_subclass_errors.py`.

Refused (accepted deviation 22): `copy(include=, exclude=)`,
`model_validate_strings` with `strict`/`extra`.

A field typed `Literal[...]`, or by a name the module binds to one
(`HookActionLiteral`), reads back as the literal's own argument
(`model_meta::literal_choice`): `FieldInfo.annotation` is one object per
annotation for the process (`resolved_annotation`), and the read takes the
argument equal to the text out of it, so `HookResult(action="deny").action
is HookActionKind.DENY`. The arguments are found once per annotation; a read
costs a dictionary hit and a comparison of the few arguments. A field of a
`Literal` the caller did not give, whose default is text that is not a name
(`LoopConstants.steer_default_mode`: `"one-at-a-time"`), reads back as the
default's own object (`model_meta::text_default_read`), which is
`FieldInfo.default`, shared by the fields of a module that state the same
text and not the literal's argument, as the compiler leaves a class body's
constant (a name is interned and is the argument); a given value is the
argument. Only the models with such a field (`LoopConstants`) look at it: the
other models' read has an empty list to test. Tests:
`test_types_literal_identity.py`, `test_types_pydantic_api.py`.

`FieldInfo.default = None` and `.default_factory = None` are assignments of
a default like any other (a setter that took `Option` read `None` as a
deletion and refused it).

**Integers past 64 bits.** A `dict[str, Any]` field takes a Python integer of
any size (`Message.metadata`, the metadata of a block or a record), and the
crate's document is a `serde_json::Value`, whose numbers stop at 64 bits. The
document stands such an integer in as an object of one key
(`protocore::json_utils::marker`, made by `py_to_value`, which the
constructors, `model_validate`, `model_copy` and a resume read through), whose
text is the integer in hex (`format(n, "x")`, which Python's limit on the
digits of a decimal integer does not reach), and every conversion out writes
the integer: `json_to_py` (dumps, field reads), the snapshot's programs
(`rt/snapshot_py.rs`), the crate's own serializers (`Value::from_serde`,
which `dumps_serde` reads: the fingerprint of a tool call, the text of a
digest, a token count, the `arguments_json` the crate writes), a prompt's
render context (an integer; one past 128 bits, which a context value cannot
hold, renders its digits as a string: `str()` the same, `repr()` quoted), and
every JSON text of the workspace: `json_utils::marker`'s writers
(`to_string`, `to_vec`, `to_vec_with`, `to_writer`, `document_to_*`, `text`,
which hand the decimal digits to `serde_json::value::RawValue`) are the only
ones - `model_dump_json`, the body of a request of the native provider (the
schema of a tool, `extra_body`, the counting request), the originals a
compaction stores, the definitions and the digest of a tool surface, the
digests of a request, `ConstantGroup.model_dump_json`. `clippy.toml` denies
`serde_json`'s writers (`to_string`, `to_vec`, `to_writer`, their `_pretty`
forms, `to_raw_value`, the `Serializer` constructors) everywhere else, and
`export/scripts/check_json_text.py` builds the shipped code against a
`serde_json` whose `Value` has no `Display`, so `value.to_string()` and
`format!("{value}")` are refused too. **The key is not a name a dictionary
can have**: it carries a random number made when the process first asks for it
(`$protocore.int.<32 hex digits>`), and a reader takes an object only when its
one key is that and its text is a hex number. A dictionary a host writes, a
model writes in the arguments of a call, or a store reads back (`{"$protocore.int":
"12"}`, `"x"`, `"[1,2]"`) is data: it was read as a number, refused by
`model_dump` and `snapshot()` or, in `model_dump_json`, written as the JSON it
held (an injection) once any wide integer had been met in the process. A
marker is never written as text (a dump, a snapshot, a pickle, a request to
a provider, a stored blob, a digest carries the integer), so a model never
reads the key and what a second process reads has its own. A pickle of a model
writes the document with the integers as numbers and `_protocore_restore`
reads them through `document_of_text` (it was the marker of the first process,
a dictionary in the second). An integer of more than 4300 digits is held,
dumped and written as the pin does (`int.str()` refused it); a JSON text that
carries one is refused on reading as the pin's reader refuses it
(`Invalid JSON: number out of range at line L column C`, a `json_invalid`
`ValidationError`), while a text of the extension's own (the crate's
`model_to_host`, a pickle) is read without the limit (`reading_own_text`,
`model_bigint::loads`). JSON text that carries a run of 19 digits or more is
read by Python's `json` (an integer to `pydantic_core`, a float to serde). The
field read, `copy` and equality use the caller's own objects as before. The
first such integer sets a flag; until then each conversion is the one it was,
and costs one relaxed atomic read (a JSON text a writer of `json_utils::marker`
makes also costs one UTF-8 check of the text, `String::from_utf8`, which
`serde_json::to_string` skips with an `unsafe` the workspace does not take).
**The flag is the process's, and is never cleared**: one integer past 64 bits
in one session leaves it on for every session of the process. From then on a
document in hand (`Value`) is written by a walk that looks at each object for a
stand-in, and any other structure the crate writes as JSON text (a tool's
definition, a request's body: `definition_json`, `request_budget::compact_json`)
is first made a `serde_json::Value` (`to_value`, a deep copy), then walked.
`to_value` refuses an integer of `u128` past 64 bits and gives one value to
the repeated keys of a `#[serde(flatten)]`, which a direct writer would write;
no type the crate writes holds either today.
Not carried: a resume takes an integer past 64 bits in `history` only (the
snapshot's other fields that the pin keeps one in are counters of a run and
`session_grants`; a resume refuses them with `ValueError`, deviation 13;
the others the pin drops are refused as any value of a wrong type is). A text that has to be changed after the crate wrote it (the dump of a model
with a host field, or a mirrored `dict[str, Any]` field that holds more than
data: a set, bytes, an object) is read back by `pydantic::document_of_text`,
which gives a text that may carry such an integer to Python's reader, and
written again by `write_json_layout` with the caller's `indent` and
`ensure_ascii` (`model.rs`: `host_dump_json`, `dump_json_beyond_data`). A
model with an integer past 64 bits in one field and a value that is not data
in another (`MemoryWriteVerdict.metadata` / `result_metadata`,
`TurnEvent.payload`) writes both as the pin does; this was a float and a
refusal until `63ed0c02`. The reading is paid only by a dump that changes the
text; `model_dump` and `model_dump_json` of a model without such a field are
the ones they were (`bench` h=3000 unchanged). Tests:
`test_types_big_integers.py`, `test_types_beyond_data.py`, `test_types_big_integer_markers.py`
(against the pin: shapes before and after a wide integer, a second process, 4300+ digits, tool arguments of a turn, every field of a snapshot),
`test_types_big_integer_text.py` (against the pin: the provider's bodies, the stored originals, a tool surface, `ConstantGroup`).

## Files

Every file this area owns matches a pattern of `export/owners.d/types.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/types.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/types.toml`, `export/gate/log_messages.d/types.toml`,
`export/gate/gate.d/types.toml` (its checks) and `export/facade/native.d/types.toml` (the
names the extension builds for its modules).
