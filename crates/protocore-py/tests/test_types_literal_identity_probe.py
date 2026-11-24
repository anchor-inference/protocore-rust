# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The identity of what a ``Literal`` field and a class constant hold: the questions.

Run as a script, it imports ``protocore`` from wherever ``sys.path`` finds it
(the installed wheel, or the pinned checkout when its path is the first
argument) and prints one JSON object: case name -> answer. Collected by pytest
it asks nothing. ``test_types_literal_identity.py`` runs it on the reference
interpreter and on the wheel and compares.

Pydantic hands back the object a ``Literal`` was declared with, not the text it
was given, so ``result.action is HookActionKind.DENY`` holds on the pin. Every
model of the pin with a ``Literal`` field is built from text that is not that
object (a string made at run time), read back by each way a caller reads a
model, and asked whether the value is the literal's own argument and the
constant the package names it by.
"""
from __future__ import annotations

import json
import sys
import typing
import warnings

warnings.simplefilter("ignore")

if __name__ == "__main__" and len(sys.argv) > 1:
    sys.path.insert(0, sys.argv[1])


def fresh(text: str) -> str:
    """``text`` as a new string object, never the interned one."""
    return "".join(list(text))


def literal_args(model: type, field: str) -> tuple:
    annotation = model.model_fields[field].annotation
    args: list = []
    stack = [annotation]
    while stack:
        top = stack.pop()
        if typing.get_origin(top) is typing.Literal:
            args.extend(typing.get_args(top))
        else:
            stack.extend(a for a in typing.get_args(top) if a is not type(None))
    return tuple(args)


def is_arg(model: type, field: str, value: object) -> bool:
    return any(value is arg for arg in literal_args(model, field))


def ask() -> dict:
    from protocore.contracts.hooks import HookActionKind, HookInvocation, HookResult
    from protocore.contracts.llm import CacheBreakpoint, ProviderDelta, ProviderDeltaKind
    from protocore.contracts.runtime_constants import LoopConstants
    from protocore.contracts.types import ContentBlockKind, HookEvent, TextBlock, ToolParameterSchema

    out: dict = {}

    def case(name: str, model: type, field: str, read: typing.Callable[[], object], constant: object = None) -> None:
        try:
            value = read()
        except Exception as error:  # noqa: BLE001 - the answer is the error
            out[name] = {"raised": type(error).__name__}
            return
        answer = {"value": str(value), "is_literal_arg": is_arg(model, field, value)}
        if constant is not None:
            answer["is_constant"] = value is constant
        out[name] = answer

    deny = fresh("deny")
    case("HookResult(action).action", HookResult, "action", lambda: HookResult(action=deny).action, HookActionKind.DENY)
    case("HookResult().action", HookResult, "action", lambda: HookResult().action, HookActionKind.ALLOW)
    case("HookResult.model_validate.action", HookResult, "action",
         lambda: HookResult.model_validate({"action": fresh("modify")}).action, HookActionKind.MODIFY)
    case("HookResult.model_validate_json.action", HookResult, "action",
         lambda: HookResult.model_validate_json('{"action": "deny"}').action, HookActionKind.DENY)
    case("HookResult.model_dump.action", HookResult, "action",
         lambda: HookResult(action=deny).model_dump()["action"], HookActionKind.DENY)
    case("HookResult.model_copy.action", HookResult, "action",
         lambda: HookResult(action=deny).model_copy().action, HookActionKind.DENY)
    for outcome in ("success", "blocked", "timeout"):
        case(f"HookInvocation.outcome={outcome}", HookInvocation, "outcome",
             lambda o=outcome: HookInvocation(hook_id="h", hook_event=HookEvent.pre_tool_use,
                                              outcome=fresh(o), duration_ms=1).outcome)
    case("ProviderDelta.finish_reason", ProviderDelta, "finish_reason",
         lambda: ProviderDelta(kind=list(ProviderDeltaKind)[0], finish_reason=fresh("length")).finish_reason)
    case("ToolParameterSchema().type", ToolParameterSchema, "type", lambda: ToolParameterSchema().type)
    case("ToolParameterSchema(type).type", ToolParameterSchema, "type",
         lambda: ToolParameterSchema(type=fresh("object")).type)
    for field, value in (("tool_deferral_mode", "off"), ("steer_default_mode", "all"),
                         ("follow_up_default_mode", "one-at-a-time"), ("rules_workspace_trust", "always"),
                         ("memory_default_scope", "session")):
        case(f"LoopConstants({field}).{field}", LoopConstants, field,
             lambda f=field, v=value: getattr(LoopConstants(**{f: fresh(v)}), f))
        case(f"LoopConstants().{field}", LoopConstants, field, lambda f=field: getattr(LoopConstants(), f))
        case(f"LoopConstants.model_validate.{field}", LoopConstants, field,
             lambda f=field, v=value: getattr(LoopConstants.model_validate({f: fresh(v)}), f))
    case("TextBlock.kind", TextBlock, "kind", lambda: TextBlock(text="x").kind, ContentBlockKind.text)

    # A default that is text and not a name is the class body's own constant:
    # the field's `default` object, one for two fields that state the same
    # text, and not the literal's argument.
    fresh_rc = LoopConstants()
    steer, follow = fresh_rc.steer_default_mode, fresh_rc.follow_up_default_mode
    for field in ("steer_default_mode", "follow_up_default_mode", "tool_deferral_mode", "rules_workspace_trust",
                  "memory_default_scope"):
        info = LoopConstants.model_fields[field]
        value = getattr(fresh_rc, field)
        out[f"LoopConstants().{field} is the field's default"] = value is info.default
        out[f"LoopConstants().{field} is an argument"] = is_arg(LoopConstants, field, value)
        out[f"LoopConstants().{field} twice"] = getattr(LoopConstants(), field) is value
        out[f"LoopConstants.model_validate({{}}).{field} is the field's default"] = (
            getattr(LoopConstants.model_validate({}), field) is info.default)
        out[f"LoopConstants.model_construct().{field} is the field's default"] = (
            getattr(LoopConstants.model_construct(), field) is info.default)
        out[f"LoopConstants(...).{field} given is an argument"] = is_arg(
            LoopConstants, field, getattr(LoopConstants(**{field: info.default}), field))
        out[f"LoopConstants.model_dump().{field} is the field's default"] = (
            LoopConstants().model_dump()[field] is info.default)
    out["LoopConstants() the two defaults are one object"] = steer is follow

    # A dataclass keeps the object it was given.
    given = fresh("5m")
    try:
        held = CacheBreakpoint(message_index=0, cache_control_type=given, rationale="r").cache_control_type
        out["CacheBreakpoint.cache_control_type is given"] = held is given
    except Exception as error:  # noqa: BLE001
        out["CacheBreakpoint.cache_control_type is given"] = type(error).__name__

    # The text constants classes of the package carry are interned, as the
    # compiler interns a constant of a class body.
    from protocore.providers.text_tool_calls import DsmlGrammar
    from protocore.runtime.turn_policies import (answer_floor, cancellation, empty_model_turn, longfile,
                                                 provider_failure, run_ceilings, terminal_nudge,
                                                 terminal_tool_finish)
    constants = [(HookActionKind, name) for name in ("ALLOW", "DENY", "MODIFY")] + [(DsmlGrammar, "name")]
    for module, cls in ((answer_floor, "AnswerFloorPolicy"), (cancellation, "CancellationPolicy"),
                        (empty_model_turn, "EmptyModelTurnPolicy"), (longfile, "LongFileConvergencePolicy"),
                        (provider_failure, "ProviderFailurePolicy"), (run_ceilings, "RunCeilingsPolicy"),
                        (terminal_nudge, "TerminalNudgePolicy"), (terminal_tool_finish, "TerminalToolFinishPolicy")):
        constants.append((getattr(module, cls), "name"))
    for cls, name in constants:
        value = getattr(cls, name)
        out[f"{cls.__name__}.{name} interned"] = sys.intern(value) is value
    out["HookResult.action annotation args are the constants"] = [
        arg is getattr(HookActionKind, arg.upper()) for arg in literal_args(HookResult, "action")
    ]
    return out


if __name__ == "__main__":
    print(json.dumps(ask(), sort_keys=True))
