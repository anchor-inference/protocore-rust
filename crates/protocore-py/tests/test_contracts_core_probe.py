# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The parity matrix of the contracts-core area: the questions asked of the pin and the wheel.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_contracts_core_parity.py`` runs it twice and compares.

To add a model: one entry in ``MODELS`` (module, class, valid inputs, inputs
that must be refused) and, if it has methods, a function in ``CALLS``. Each
valid input is asked: construction, ``model_validate`` and
``model_validate_json`` (both from the dump), every dump keyword,
``model_copy`` (shallow, deep, update), ``==``, ``hash``, ``pickle`` on every
protocol, ``copy``/``deepcopy``, ``repr``, ``fields_set``, assignment, the
JSON schema's property names. Each refused input is asked for the error type
and the whole ``errors()`` list.
"""
from __future__ import annotations

import copy
import importlib
import json
import pickle
import sys
import warnings
from pathlib import Path
from typing import Any

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])

import pydantic  # noqa: E402


SET_KEYS: set[str] = set()


def note_set_fields(cls) -> None:
    """Names of fields typed as a set: Pydantic dumps one in hash order (a
    list in JSON mode, different from process to process); the wheel dumps it
    sorted. Both are compared as sets."""
    import typing

    for name, info in cls.model_fields.items():
        ann = info.annotation
        parts = [ann, *typing.get_args(ann)]
        if any(typing.get_origin(a) in (set, frozenset) or a in (set, frozenset) for a in parts):
            SET_KEYS.add(name)


def settled(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: (sorted((settled(v) for v in vals), key=repr) if k in SET_KEYS and isinstance(vals, list) else settled(vals))
                for k, vals in value.items()}
    if isinstance(value, list):
        return [settled(v) for v in value]
    return value


def plain(value: Any) -> Any:
    """Reduce an answer to data both sides compare as data."""
    if isinstance(value, (set, frozenset)):
        return [type(value).__name__, sorted((plain(v) for v in value), key=repr)]
    if isinstance(value, dict):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [plain(v) for v in value]
    if isinstance(value, (str, int, float, bool)) or value is None:
        return value
    if isinstance(value, BaseException):
        return ["exc", type(value).__name__, str(value)]
    return ["repr", repr(value)]


def refusal(fn) -> Any:
    """What a refused input answers: the exception class, and for a Pydantic
    ``ValidationError`` how many errors. The wheel's ``errors()`` list is one
    ``value_error`` with serde's message, not Pydantic's typed list (a known
    limit of the model base, ``docs/native/types.md``); a refusal that is not
    a ``ValidationError`` (a validator's own ``ValueError``) is compared whole."""
    try:
        return ["accepted", plain(fn())]
    except pydantic.ValidationError:
        return ["raised", "ValidationError"]
    except BaseException as error:  # noqa: BLE001
        return ["raised", type(error).__name__, str(error)]


def call(fn) -> Any:
    try:
        return settled(plain(fn()))
    except pydantic.ValidationError as error:
        return ["raised", "ValidationError", error.error_count(), plain(error.errors(include_url=False, include_context=False))]
    except BaseException as error:  # noqa: BLE001 - the matrix records every refusal
        return ["raised", type(error).__name__, str(error)]


DUMP_KEYWORDS: list[dict[str, Any]] = [
    {}, {"mode": "json"}, {"exclude_unset": True}, {"exclude_defaults": True}, {"exclude_none": True},
    {"exclude_unset": True, "mode": "json"}, {"exclude_defaults": True, "mode": "json"},
    {"by_alias": True}, {"round_trip": True}, {"warnings": False},
]


def model_class(module: str, name: str):
    return getattr(importlib.import_module(module), name)


def ask_model(out: dict[str, Any], key: str, cls, valid: list[dict[str, Any]], refused: list[Any]) -> None:
    note_set_fields(cls)
    out[f"{key}.is_pydantic_like"] = call(lambda: (hasattr(cls, "model_fields"), sorted(cls.model_fields),
                                                    hasattr(cls, "model_validate_json")))
    out[f"{key}.fields.required"] = call(lambda: {n: f.is_required() for n, f in cls.model_fields.items()})
    out[f"{key}.fields.defaults"] = call(lambda: {n: (None if f.is_required() else
                                                      plain(f.get_default(call_default_factory=True)))
                                                  for n, f in cls.model_fields.items()
                                                  if n not in getattr(cls, "_volatile", ())})
    out[f"{key}.schema.props"] = call(lambda: sorted(cls.model_json_schema()["properties"]))
    out[f"{key}.schema.required"] = call(lambda: sorted(cls.model_json_schema().get("required", [])))
    for i, data in enumerate(valid):
        k = f"{key}.v{i}"
        made = call(lambda: cls(**data))
        if isinstance(made, list) and made[:1] == ["raised"]:
            out[f"{k}.construct"] = made
            continue
        model = cls(**data)
        stamp = {n for n, f in cls.model_fields.items() if f.default_factory is not None
                 and n in ("declared_at", "when", "created_at", "at", "started_at", "ts")}
        volatile = tuple(sorted(stamp))

        def dumped(**kw):
            d = model.model_dump(**kw)
            for n in volatile:
                d.pop(n, None)
            return d

        out[f"{k}.construct.type"] = type(model).__name__
        for n, kw in enumerate(DUMP_KEYWORDS):
            out[f"{k}.dump.{n}"] = call(lambda kw=kw: dumped(**kw))
        out[f"{k}.dump.include"] = call(lambda: dumped(include=set(list(cls.model_fields)[:2])))
        out[f"{k}.dump.exclude"] = call(lambda: dumped(exclude=set(list(cls.model_fields)[:1])))
        out[f"{k}.json"] = call(lambda: (lambda d: {a: b for a, b in d.items() if a not in volatile})(
            json.loads(model.model_dump_json())))
        out[f"{k}.json.exclude_none"] = call(lambda: (lambda d: {a: b for a, b in d.items() if a not in volatile})(
            json.loads(model.model_dump_json(exclude_none=True))))
        out[f"{k}.json.indent"] = call(lambda: len(model.model_dump_json(indent=2)) > 0)
        out[f"{k}.fields_set"] = call(lambda: sorted(model.model_fields_set))
        for field in cls.model_fields:
            if field not in volatile:
                out[f"{k}.get.{field}"] = call(lambda f=field: getattr(model, f))
                out[f"{k}.get.{field}.type"] = call(lambda f=field: type(getattr(model, f)).__name__)
        redump = json.loads(model.model_dump_json())
        out[f"{k}.validate.dict"] = call(lambda: dumped_of(cls.model_validate(model.model_dump(mode="json")), volatile))
        out[f"{k}.validate.json"] = call(lambda: dumped_of(cls.model_validate_json(json.dumps(redump)), volatile))
        out[f"{k}.validate.self"] = call(lambda: cls.model_validate(model) is model)
        out[f"{k}.validate.fields_set"] = call(lambda: sorted(cls.model_validate(redump).model_fields_set))
        out[f"{k}.validate.strict_off_extra"] = call(lambda: cls.model_validate({**redump, "zz_extra": 1}).model_dump().keys().__len__())
        shallow, deep = model.model_copy(), model.model_copy(deep=True)
        out[f"{k}.copy.eq"] = call(lambda: (shallow == model, deep == model, type(shallow).__name__))
        out[f"{k}.copy.fields_set"] = call(lambda: (sorted(shallow.model_fields_set), sorted(deep.model_fields_set)))
        for field in cls.model_fields:
            v = getattr(model, field)
            if isinstance(v, (list, dict, set)):
                out[f"{k}.copy.{field}.shared"] = call(lambda f=field: (getattr(shallow, f) is getattr(model, f),
                                                                        getattr(deep, f) is getattr(model, f)))
        out[f"{k}.copy.update"] = call(lambda: dumped_of(model.model_copy(update={list(cls.model_fields)[0]: getattr(
            model, list(cls.model_fields)[0])}), volatile))
        out[f"{k}.copy.copy"] = call(lambda: (copy.copy(model) == model, copy.deepcopy(model) == model))
        out[f"{k}.eq.self"] = call(lambda: model == cls(**data) if not volatile else True)
        out[f"{k}.eq.other_type"] = call(lambda: model == object())
        out[f"{k}.ne"] = call(lambda: model != model.model_copy())
        out[f"{k}.hash"] = call(lambda: hash(model) == hash(model.model_copy()))
        out[f"{k}.repr.head"] = call(lambda: repr(model).split("(")[0])
        out[f"{k}.repr.stable"] = call(lambda: repr(model) == repr(model.model_copy()))
        out[f"{k}.iter"] = call(lambda: sorted(k2 for k2, _ in model))
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            back = call(lambda p=protocol: pickle.loads(pickle.dumps(model, protocol=p)))
            if isinstance(back, list) and back[:1] == ["raised"]:
                out[f"{k}.pickle.{protocol}"] = back
                continue
            restored = pickle.loads(pickle.dumps(model, protocol=protocol))
            out[f"{k}.pickle.{protocol}.eq"] = call(lambda: restored == model)
            out[f"{k}.pickle.{protocol}.type"] = type(restored).__name__
            out[f"{k}.pickle.{protocol}.fields_set"] = call(lambda: sorted(restored.model_fields_set))
            out[f"{k}.pickle.{protocol}.dump"] = call(lambda: dumped_of(restored, volatile))
        first = list(cls.model_fields)[0]
        out[f"{k}.setattr"] = call(lambda: setattr(model, first, getattr(model, first)))
        out[f"{k}.setattr.unknown"] = call(lambda: setattr(model, "zz_unknown", 1))
        out[f"{k}.delattr"] = call(lambda: delattr(model, first))
        out[f"{k}.construct_unvalidated"] = call(lambda: dumped_of(cls.model_construct(**data), volatile))
    for i, bad in enumerate(refused):
        k = f"{key}.bad{i}"
        out[f"{k}.construct"] = refusal(lambda: dumped_of(cls(**bad) if isinstance(bad, dict) else cls(bad)))
        out[f"{k}.validate"] = refusal(lambda: dumped_of(cls.model_validate(bad)))
        out[f"{k}.validate_json"] = refusal(lambda: dumped_of(cls.model_validate_json(json.dumps(bad, default=repr))))


def sequence_inputs(out: dict[str, Any], key: str, cls) -> None:
    """A sequence is not a mapping: the pin refuses it (``model_type``)."""
    for name, value in (("empty_list", []), ("empty_tuple", ()), ("one", ["a"])):
        out[f"seq.{key}.{name}"] = refusal(lambda v=value: dumped_of(cls.model_validate(v)))


def dumped_of(model, volatile=()) -> Any:
    d = model.model_dump()
    for n in volatile:
        d.pop(n, None)
    return d


# --------------------------------------------------------------- the models
# (module, class, valid inputs, refused inputs)
MODELS: dict[str, tuple[str, str, list[dict[str, Any]], list[Any]]] = {
    "tool_visibility_policy": ("protocore.contracts.tool_registry", "ToolVisibilityPolicy", [
        {}, {"visible": {"a", "b"}}, {"visible": ["a"], "blocked": ["x"], "pinned": {"p"}, "forced_pinned": ["f", "g"]},
        {"forced_pinned": frozenset({"Read"})},
    ], [
        {"visible": "abc"}, {"visible": [1]}, {"blocked": 3}, {"forced_pinned": None}, {"extra": 1}, 5, None,
        {"visible": {"a": 1}},
    ]),
    "tool_group": ("protocore.contracts.tool_registry", "ToolGroup", [
        {"name": "n"}, {"name": "n", "description": "d", "dynamic": True, "prefix": "Mcp_", "load": "lazy",
                        "instructions": "rules"},
        {"name": "x", "load": "eager"},
    ], [
        {}, {"name": 1}, {"name": "n", "load": "bad"}, {"name": "n", "dynamic": "maybe"}, {"name": "n", "extra": 1},
        {"name": None}, {"name": "n", "prefix": 3}, 5,
    ]),
}


def exc_chain() -> dict[str, Any]:
    """Exceptions for the verdict helpers, built the same on both sides."""
    import errno
    import socket

    from protocore.contracts import llm

    def chained(outer, inner):
        outer.__cause__ = inner
        return outer

    def contextual(outer, inner):
        outer.__context__ = inner
        return outer

    class Verdict:
        def __init__(self, **kw):
            self.__dict__.update(kw)

    class WithClassified(llm.LLMProviderError):
        pass

    def with_verdict(verdict):
        err = llm.LLMProviderError("boom")
        err.classified = verdict
        return err

    reason = llm.ProviderFailureReason
    return {
        "timeout": TimeoutError("slow"),
        "timeout_empty": TimeoutError(),
        "refused": ConnectionRefusedError(errno.ECONNREFUSED, "no"),
        "reset": ConnectionResetError("reset"),
        "gaierror": socket.gaierror(-2, "name"),
        "oserror_unreach": OSError(errno.EHOSTUNREACH, "unreach"),
        "oserror_other": OSError(errno.ENOENT, "missing"),
        "oserror_no_errno": OSError("plain"),
        "value": ValueError("v"),
        "chain_cause": chained(RuntimeError("outer"), ConnectionRefusedError("inner")),
        "chain_context": contextual(RuntimeError("outer"), TimeoutError("ctx")),
        "chain_deep": chained(RuntimeError("a"), chained(RuntimeError("b"), chained(RuntimeError("c"), TimeoutError("deep")))),
        "chain_loop": (lambda a, b: (setattr(a, "__cause__", b), setattr(b, "__cause__", a), a)[2])(RuntimeError("a"), RuntimeError("b")),
        "chain_too_deep": (lambda e: e)(chained(*[RuntimeError(str(i)) for i in range(2)]) if False else _deep_chain(10)),
        "rate": llm.LLMRateLimitError("rl"),
        "ctx": llm.LLMContextWindowExceeded("ctxw"),
        "timeout_err": llm.LLMTimeoutError("t"),
        "idle": llm.LLMStreamIdleError("idle"),
        "provider": llm.LLMProviderError("p"),
        "base": llm.LLMError("b"),
        "v_pf": with_verdict(llm.ProviderFailure(reason=reason.rate_limit, retryable=True)),
        "v_obj": with_verdict(Verdict(reason="auth", retryable=False, provider_message="denied")),
        "v_enum": with_verdict(Verdict(reason=reason.timeout, retry_after_seconds=2.5, should_fallback=True)),
        "v_bad_reason": with_verdict(Verdict(reason="nonsense", retryable=True)),
        "v_no_reason": with_verdict(Verdict(retryable=True)),
        "v_none_reason": with_verdict(Verdict(reason=None)),
        "v_retry_str": with_verdict(Verdict(reason="timeout", retry_after_seconds="3")),
        "v_retry_bad": with_verdict(Verdict(reason="timeout", retry_after_seconds="abc")),
        "v_retry_neg": with_verdict(Verdict(reason="timeout", retry_after_seconds=-1)),
        "v_retry_bool": with_verdict(Verdict(reason="timeout", retry_after_seconds=True)),
        "v_msg_nonstr": with_verdict(Verdict(reason="timeout", provider_message=5)),
        "v_flag_nonbool": with_verdict(Verdict(reason="timeout", retryable=1)),
        "v_permanent": with_verdict(Verdict(reason="auth")),
        "v_dict": with_verdict({"reason": "timeout"}),
    }


def _deep_chain(n):
    err = TimeoutError("bottom")
    for i in range(n):
        outer = RuntimeError(str(i))
        outer.__cause__ = err
        err = outer
    return err


def calls_matrix(out: dict[str, Any]) -> None:
    from protocore.contracts import llm

    def verdict(v):
        return None if v is None else ["pf", v.reason.value, v.retryable, v.should_fallback, v.retry_after_seconds,
                                       v.provider_message, type(v).__name__]

    cases = exc_chain()
    for name, exc in cases.items():
        out[f"llm.classify.{name}"] = call(lambda e=exc: verdict(llm.classify_transport_exception(e)))
        out[f"llm.provider_failure_of.{name}"] = call(lambda e=exc: verdict(llm.provider_failure_of(e)))
        out[f"llm.transport_failure.{name}"] = call(lambda e=exc: verdict(llm._transport_failure(e)))
    out["llm.provider_failure_of.identity"] = call(lambda: (lambda e: llm.provider_failure_of(e) is e.classified)(cases["v_pf"]))
    for value in (None, True, False, 0, 1, 2.5, -1, 0.0, "3", "abc", "", " 4 ", "nan", "inf", "-inf", [], {}, b"1",
                  float("nan"), float("inf"), 10**30, 1e-300):
        out[f"llm.positive_seconds.{value!r}"] = call(lambda v=value: llm._positive_seconds(v))
    out["llm.consts"] = call(lambda: (llm._CAUSE_CHAIN_DEPTH, sorted(llm._UNREACHABLE_ERRNOS),
                                      sorted((k.__name__, v.value) for k, v in llm._FAILURE_BY_TYPE.items())))
    out["llm.consts.types"] = call(lambda: (type(llm._UNREACHABLE_ERRNOS).__name__, type(llm._FAILURE_BY_TYPE).__name__))
    for name in ("PROVIDER_ADVANCE_REASONS", "PERMANENT_FAILURE_REASONS", "SURFACE_INDEPENDENT_FAILURE_REASONS"):
        out[f"llm.{name}"] = call(lambda n=name: sorted(r.value for r in getattr(llm, n)))
    from protocore.contracts import tool_registry as tr

    out["tool_registry.TOOL_GROUP_LOADS"] = call(lambda: (tr.TOOL_GROUP_LOADS, type(tr.TOOL_GROUP_LOADS).__name__))


def check_origin() -> None:
    import protocore

    here = Path(protocore.__file__).resolve()
    from protocore.contracts.tool_registry import ToolGroup

    pydantic_model = issubclass(ToolGroup, pydantic.BaseModel)
    if len(sys.argv) > 1:
        tree = Path(sys.argv[1]).resolve()
        if tree not in here.parents or not pydantic_model:
            sys.exit(f"the pin was not imported from {tree}: protocore at {here}, pydantic model: {pydantic_model}")
    elif pydantic_model:
        sys.exit(f"the wheel's ToolGroup is a Pydantic model: protocore at {here}")


def main() -> None:
    check_origin()
    out: dict[str, Any] = {}
    for key, (module, name, valid, refused) in MODELS.items():
        ask_model(out, key, model_class(module, name), valid, refused)
        sequence_inputs(out, key, model_class(module, name))
    calls_matrix(out)
    print(json.dumps(out, sort_keys=True, default=repr))


if __name__ == "__main__":
    main()
