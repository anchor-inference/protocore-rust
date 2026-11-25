# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The refusal of a native model as the reference words it.

A native model reads its input with serde, which stops at the first thing
wrong and says it in its own words. The reference is a Pydantic model: one
``ValidationError`` with a line per field that is wrong, each with its type,
location, message, input and context. Once the native reading has refused an
input, the input is validated again by a Pydantic model of the same fields
(the *mirror*), made once per class from the catalog of the pin - the field
annotations with their constraints, which fields are required, the class's
``extra`` - and its ``ValidationError`` is the answer. So only an input that
is refused pays for it; a valid one never reaches this module.

The pin's field validators run in the mirror where the pin runs them, each
the crate's own check: one that reads the input before its type
(``mode="before"``) changes what is refused (``BEFORE``), and one that reads
the field after its type (``AFTER``) places a refusal of a value of the
right type on the field, beside the refusals of the other fields. Each table
holds one entry per field the catalog lists; ``install`` refuses a field it
does not know. The pin's model validators are the native class's own checks
(``_checking``). When the mirror accepts what the native reading refused,
the native error stands.
"""
from __future__ import annotations

import base64
import binascii
import contextlib
import json
import threading
import types
import typing
from typing import Any

# (module, class) -> (extra, the fields read before their type, whether the
# class checks the whole document, the fields read after their type), set by
# the binding from the catalog.
CATALOG: dict[tuple[str, str], tuple[str | None, tuple[str, ...], bool, tuple[str, ...]]] = {}

# The crate's check of a field (``model.rs``, ``field_check``), set by the binding.
native_field_check: Any = None

_MIRRORS: dict[type, type] = {}
_STATE = threading.local()


# ------------------------------------------- validators that read first


def _declarations(value: Any) -> Any:
    # AttemptLedger.declared_deliverables: a list of declarations is keyed by path.
    if isinstance(value, list):
        from protocore.contracts.attempt_ledger import DeliverableDeclaration

        result: dict[str, object] = {}
        for entry in value:
            if isinstance(entry, DeliverableDeclaration):
                result[entry.path] = entry
            elif isinstance(entry, dict):
                path = entry.get("path")
                if isinstance(path, str) and path:
                    result[path] = entry
        return result
    return value


def _image_data(value: Any) -> Any:
    # ToolResultImage.data: text is base64.
    if isinstance(value, str):
        try:
            return base64.b64decode(value, validate=True)
        except (binascii.Error, ValueError) as exc:
            raise ValueError("ToolResultImage.data text must be base64") from exc
    return value


def _tool_names(value: Any) -> Any:
    # ToolSearchInput.select: a comma-separated string is a list of names.
    if isinstance(value, str):
        return [name for name in (part.strip() for part in value.split(",")) if name]
    return value


def _unit_content(value: Any) -> Any:
    # WorkspaceUnit.content: "base64:" text is decoded, other text is UTF-8.
    if isinstance(value, str):
        prefix = "base64:"
        if value.startswith(prefix):
            try:
                return base64.b64decode(value[len(prefix):], validate=True)
            except (binascii.Error, ValueError) as exc:
                raise ValueError("WorkspaceUnit.content base64 body is malformed") from exc
        return value.encode("utf-8")
    return value


def _native(model: str, field: str) -> Any:
    # The crate's own check of the field (``native_field_check``, set by the
    # binding when it loads this module).
    def check(value: Any) -> Any:
        return native_field_check(model, field, value)

    return check


def _types(name: str, **keywords: Any) -> Any:
    # A native function of ``protocore.contracts.types`` the pin's validator calls.
    def check(value: Any) -> Any:
        import protocore.contracts.types as types_

        return getattr(types_, name)(value, **keywords)

    return check


def _ui_payload(value: Any) -> Any:
    # ToolResult.ui_payload: None stays None, a mapping holds finite floats.
    if value is None:
        return None
    return _types("_reject_non_finite_floats", field="ToolResult.ui_payload")(value)


def _evidence(name: str, field_name: str | None = None) -> Any:
    # A native function of ``protocore.contracts.evidence``, given the field's
    # name (the validator's own or the one it states).
    def check(value: Any, info: Any) -> Any:
        import protocore.contracts.evidence as evidence

        return getattr(evidence, name)(value, field_name=field_name or info.field_name)

    return check


def _memory_kind(default: bool) -> Any:
    # RememberInput.kind / RecallInput.kind: stripped, a blank one coalesced.
    def check(value: Any) -> Any:
        import protocore.tools.memory as memory

        normalised = memory._normalise_kind(value)
        if default and normalised is None:
            return memory.DEFAULT_MEMORY_KIND
        return normalised

    return check


# The pin's field validators that run after the field's type (every one the
# catalog lists; ``install`` refuses a field the table does not know), each
# the crate's own check: a refusal of a value of the right type is placed on
# the field, as the pin's validator places it.
AFTER: dict[tuple[str, str], Any] = {
    ("ToolResultImage", "mime_type"): _native("ToolResultImage", "mime_type"),
    ("ToolResultImage", "metadata"): _types("_reject_non_finite_floats", field="ToolResultImage.metadata"),
    ("ToolUseBlock", "arguments_json"): _native("ToolUseBlock", "arguments_json"),
    ("ToolResultBlock", "metadata"): _types("_reject_non_finite_floats", field="ToolResultBlock.metadata"),
    ("ToolResultBlock", "images"): _types("_cap_tool_images", field="ToolResultBlock.images"),
    ("Message", "content_blocks"): tuple,
    ("Message", "metadata"): _types("_reject_non_finite_floats", field="Message.metadata"),
    ("Message", "reasoning_items"): lambda value: tuple(value) if value else None,
    ("ToolResult", "images"): _types("_cap_tool_images", field="ToolResult.images"),
    ("ToolResult", "ui_payload"): _ui_payload,
    ("Event", "payload"): _types("_reject_non_finite_floats", field="Event.payload"),
    ("AgentEnvelope", "payload"): _native("AgentEnvelope", "payload"),
    ("ToolCallRecord", "arguments_json"): _native("ToolCallRecord", "arguments_json"),
    ("SubagentTask", "task_prompt"): _native("SubagentTask", "task_prompt"),
    ("RememberInput", "kind"): _memory_kind(default=True),
    ("RecallInput", "kind"): _memory_kind(default=False),
    ("RequirementsManifest", "requirements"): _evidence("canonical_frozen_object", "requirements"),
    ("EvidenceRecord", "metadata"): _evidence("canonical_frozen_object", "evidence metadata"),
    ("EvidenceProducerBinding", "producer_id"): _evidence("require_nonempty_identifier"),
    ("EvidenceProducerBinding", "producer_revision"): _evidence("require_nonempty_identifier"),
    ("InheritedEvidencePrefix", "source_id"): _evidence("require_nonempty_identifier"),
    ("InheritedEvidencePrefix", "digest"): _evidence("require_nonempty_identifier"),
}

BEFORE: dict[tuple[str, str], Any] = {
    ("AttemptLedger", "declared_deliverables"): _declarations,
    ("ToolResultImage", "data"): _image_data,
    ("ToolSearchInput", "select"): _tool_names,
    ("WorkspaceUnit", "content"): _unit_content,
}


def install(catalog: dict[tuple[str, str], tuple[str | None, tuple[str, ...], bool, tuple[str, ...]]]) -> None:
    for (_module, name), (_extra, before, _checked, after) in catalog.items():
        for field in before:
            if (name, field) not in BEFORE:
                raise RuntimeError(f"{name}.{field} is read by a validator before its type, and the "
                                   "native refusal does not run that step")
        for field in after:
            if (name, field) not in AFTER:
                raise RuntimeError(f"{name}.{field} is read by a validator after its type, and the "
                                   "native refusal does not run that step")
    CATALOG.update(catalog)


# ----------------------------------------------------------- the mirror


def _is_native_model(hint: Any) -> bool:
    return isinstance(hint, type) and (hint.__module__, hint.__name__) in CATALOG


def _key(cls: type) -> str:
    return "_mirror__" + f"{cls.__module__}.{cls.__qualname__}".replace(".", "_")


def _contains_native(hint: Any) -> bool:
    if _is_native_model(hint):
        return True
    return any(_contains_native(arg) for arg in typing.get_args(hint) if not isinstance(arg, (list, str)))


def _translate(hint: Any, found: list[type]) -> Any:
    """``hint`` with every native model in it replaced by its mirror (by name, resolved on rebuild)."""
    if not _contains_native(hint):
        return hint
    if _is_native_model(hint):
        found.append(hint)
        return typing.ForwardRef(_key(hint))
    origin = typing.get_origin(hint)
    args = typing.get_args(hint)
    if origin is typing.Annotated:
        return typing.Annotated[(_translate(args[0], found), *hint.__metadata__)]
    if origin is typing.Union or origin is types.UnionType:
        return typing.Union[tuple(_translate(arg, found) for arg in args)]
    translated = tuple(arg if arg is Ellipsis else _translate(arg, found) for arg in args)
    if origin in (list, dict, tuple, set, frozenset):
        return origin[translated]
    if isinstance(origin, type) and origin.__module__ == "collections.abc":
        return origin[translated if len(translated) > 1 else translated[0]]
    raise TypeError(f"no mirror for the annotation {hint!r}")


@contextlib.contextmanager
def _native_reading():
    """The native class reads an input itself: its refusal is not worded again."""
    _STATE.depth = getattr(_STATE, "depth", 0) + 1
    try:
        yield
    finally:
        _STATE.depth -= 1


def _walk(root: Any, loc: tuple) -> Any:
    at = root
    for step in loc:
        try:
            at = at[step]
        except (KeyError, IndexError, TypeError):
            try:
                at = getattr(at, step)
            except (AttributeError, TypeError):
                return root
    return at


def _as_reference(lines: list[dict], given: Any) -> list[dict]:
    """The lines of a refusal by the native class's own checks, as Pydantic words a validator's.

    A check is a validator in the pin: its ``ValueError`` is the line's
    context, and the input is the value it was about (the document, or the
    field), which the native reading leaves out.
    """
    out = []
    for line in lines:
        if line["type"] != "value_error":
            out.append({key: line[key] for key in ("type", "loc", "input", "ctx") if key in line})
            continue
        error = line.get("ctx", {}).get("error")
        out.append({"type": "value_error", "loc": line["loc"], "input": _walk(given, line["loc"]),
                    "ctx": {"error": error if isinstance(error, ValueError) else ValueError(_message(line))}})
    return out


def _message(line: dict) -> str:
    """The text of a check's refusal, without the prefix Pydantic puts before it."""
    message = str(line.get("ctx", {}).get("error"))
    while message.startswith("Value error, "):
        message = message[len("Value error, "):]
    return message


def _plain(value: Any) -> Any:
    """A validated mirror's values as the native class reads them: the fields set, nested ones too."""
    if "__protocore_native__" in type(value).__dict__:
        return {name: _plain(getattr(value, name)) for name in value.model_fields_set}
    if type(value) in (list, tuple):
        # A list, not a generator: a generator is run by the C call of ``list(...)`` once per level, which
        # puts a frame of the interpreter on the thread's stack for each (a thread of 256 KiB ended the process
        # at 500 levels, where the interpreter's own limit would have raised ``RecursionError``).
        return type(value)([_plain(item) for item in value])
    if type(value) is dict:
        return {key: _plain(item) for key, item in value.items()}
    return value


def _checking(native: type) -> Any:
    """The native class's own checks, run where the pin runs its model validators.

    An ``after`` validator, as the pin's are: the input reaches the fields as
    it was given (JSON text stays JSON), and the checks read the values the
    fields took.
    """
    import pydantic

    def check(self: Any) -> Any:
        values = _plain(self)
        with _native_reading():
            try:
                native.model_validate(values)
            except pydantic.ValidationError as exc:
                lines = exc.errors(include_url=False)
                whole = [line for line in lines if line["type"] == "value_error" and not line["loc"]]
                if len(whole) == len(lines) == 1:
                    raise ValueError(_message(whole[0])) from None
                raise pydantic.ValidationError.from_exception_data(
                    native.__name__, _as_reference(lines, values)) from None
        return self

    return pydantic.model_validator(mode="after")(check)


def _base() -> type:
    import pydantic
    from pydantic._internal._model_construction import ModelMetaclass

    base = globals().get("_Base")
    if base is not None:
        return base

    class _Mirrored(ModelMetaclass):
        # A value of the native class passes where its mirror is declared, as
        # an instance of the pin's class does in the pin.
        def __instancecheck__(cls, obj: Any) -> bool:
            native = cls.__dict__.get("__protocore_native__")
            return (native is not None and isinstance(obj, native)) or super().__instancecheck__(obj)

    class _Base(pydantic.BaseModel, metaclass=_Mirrored):
        pass

    globals()["_Base"] = _Base
    return _Base


def _make(native: type, found: list[type]) -> type:
    import pydantic

    extra, before, checked, _after = CATALOG[(native.__module__, native.__name__)]
    base = _base()
    annotations: dict[str, Any] = {}
    namespace: dict[str, Any] = {"__module__": __name__, "__qualname__": native.__name__,
                                 "__protocore_native__": native, "__annotations__": annotations}
    for name, info in native.model_fields.items():
        hint = _translate(info.rebuild_annotation(), found)
        if (native.__name__, name) in AFTER:
            hint = typing.Annotated[hint, pydantic.AfterValidator(AFTER[(native.__name__, name)])]
        if name in before:
            hint = typing.Annotated[hint, pydantic.BeforeValidator(BEFORE[(native.__name__, name)])]
        annotations[name] = hint
        # A default is never validated, so any value stands for one.
        if not info.is_required():
            namespace[name] = None
    if checked:
        namespace["protocore_native_check"] = _checking(native)
    namespace["model_config"] = pydantic.ConfigDict(
        extra=extra or "ignore", arbitrary_types_allowed=True, defer_build=True)
    return type(base)(native.__name__, (base,), namespace)


def mirror(native: type) -> type:
    """The Pydantic model that refuses what ``native`` refuses, as the pin does."""
    made = _MIRRORS.get(native)
    if made is not None:
        return made
    pending, new = [native], {}
    while pending:
        cls = pending.pop()
        if cls in _MIRRORS or cls in new:
            continue
        found: list[type] = []
        new[cls] = _make(cls, found)
        pending.extend(found)
    _MIRRORS.update(new)
    namespace = {_key(cls): made for cls, made in _MIRRORS.items()}
    for made in new.values():
        made.model_rebuild(force=True, _types_namespace=namespace)
    return _MIRRORS[native]


def refuse(native: type, given: Any, mode: str, title: str, refused: Any) -> Any:
    """The reference's ``ValidationError`` for ``given``, which the native reading refused with ``refused``.

    ``mode`` is ``"python"`` (a mapping, keywords) or ``"json"`` (the text of
    ``model_validate_json``); ``title`` is the class the error is about (a
    subclass of ``native`` names itself). ``None`` keeps ``refused``: the
    native class is reading for a mirror here.
    """
    import pydantic

    if getattr(_STATE, "depth", 0):
        return None
    model = mirror(native)
    try:
        with _native_reading():
            if mode == "json":
                model.model_validate_json(given)
            elif mode == "strings":
                model.model_validate_strings(given)
            else:
                model.model_validate(given)
    except pydantic.ValidationError as exc:
        found = exc
    else:
        # What the mirror takes, the native reading refused on its own terms.
        document = json.loads(given) if mode == "json" else given
        found = pydantic.ValidationError.from_exception_data(
            title, _as_reference(refused.errors(include_url=False), document),
            input_type="json" if mode == "json" else "python")
    if found.title == title:
        return found
    lines = [{key: line[key] for key in ("type", "loc", "input", "ctx") if key in line}
             for line in found.errors(include_url=False)]
    return pydantic.ValidationError.from_exception_data(title, lines, input_type="json" if mode == "json" else "python")


def validate_json_object(native: type, cls: type, data: Any, context: Any) -> Any:  # noqa: ARG001 - native: kept for the caller's shape
    """``cls.model_validate_json(data)`` for a ``data`` that is not a ``str`` the native reading takes.

    Pydantic reads the JSON of ``model_validate_json`` from a ``str``, ``bytes`` or
    ``bytearray`` and refuses any other object with a ``ValidationError``
    (``json_type``). Bytes are text when they are UTF-8 and do not start with a byte
    order mark (the reference's reader refuses one); the text is read as a ``str``
    is. A ``str`` that is not UTF-8 (a lone surrogate) is Pydantic's ``string_unicode``.
    An input that is not text, and a text the reading refuses as JSON, is
    refused by the mirror, which words it as the reference does (its ``input`` is
    the bytes the caller gave).
    """
    import pydantic

    text = None
    if isinstance(data, (bytes, bytearray)):
        try:
            text = bytes(data).decode("utf-8")
        except UnicodeDecodeError:
            text = None
        if text is not None and text.startswith("\ufeff"):
            text = None
    if text is not None:
        passed = {} if context is None else {"context": context}
        try:
            return cls.model_validate_json(text, **passed)
        except pydantic.ValidationError as error:
            if not any(line["type"] == "json_invalid" for line in error.errors(include_url=False)):
                raise
    found = refuse_json_input(cls, data)
    if found is None:
        raise TypeError(f"{cls.__name__}.model_validate_json() takes a str, bytes or bytearray, not {type(data).__name__}")
    raise found


_JSON_OBJECT: Any = None


def refuse_json_input(cls: type, data: Any) -> Any:
    """The reference's ``ValidationError`` about ``cls`` for the JSON ``data`` that is not an object it can read
    (not a ``str``, ``bytes`` or ``bytearray``, or not JSON), worded by Pydantic's own reader; ``None`` for
    ``data`` that is JSON."""
    global _JSON_OBJECT
    import pydantic

    if _JSON_OBJECT is None:
        _JSON_OBJECT = pydantic.TypeAdapter(typing.Any)
    try:
        _JSON_OBJECT.validate_json(data)
    except pydantic.ValidationError as error:
        lines = [{key: line[key] for key in ("type", "loc", "input", "ctx") if key in line}
                 for line in error.errors(include_url=False)]
        return pydantic.ValidationError.from_exception_data(cls.__name__, lines, input_type="json")
    return None


def refuse_strings(cls: type, given: Any, refused: Any) -> Any:
    """The reference's ``ValidationError`` for ``cls.model_validate_strings(given)``, which the
    native reading refused with ``refused``; ``None`` for a class that is not a native model
    itself (a subclass's validators are not the mirror's)."""
    if not _is_native_model(cls):
        return None
    return refuse(cls, given, "strings", cls.__name__, refused)
