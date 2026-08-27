# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""AskUser tool — native models, Python Tool adapter."""
from __future__ import annotations

import copy
from typing import Any, ClassVar

from protocore._native.contracts.ask_user import (
    ASK_USER_HEADER_MAX_LENGTH,
    ASK_USER_MAX_OPTIONS,
    ASK_USER_MAX_QUESTIONS,
    ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH,
    ASK_USER_OPTION_LABEL_MAX_LENGTH,
    ASK_USER_PREVIEW_MAX_LENGTH,
    ASK_USER_QUESTION_MAX_LENGTH,
    ASK_USER_TOOL_NAME,
    AskUserAnswer,
    AskUserInput,
    AskUserOption,
    AskUserOutput,
    AskUserQuestion,
)
from protocore.contracts.tools import Tool, ToolContext, ToolError
from protocore.contracts.types import ToolDefinition, ToolParameterSchema, ToolResult


class AskUserPauseRequested(ToolError):
    """Sentinel raised by :meth:`AskUserTool.invoke`."""

    def __init__(self, payload: AskUserInput) -> None:
        super().__init__(f"ask_user paused: {len(payload.questions)} question(s)")
        self.payload = payload


def _inline_json_schema(schema: dict[str, Any]) -> dict[str, Any]:
    defs: dict[str, Any] = schema.get("$defs", {})

    def _resolve(node: Any) -> Any:
        if isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str) and ref.startswith("#/$defs/"):
                target = defs.get(ref.rsplit("/", 1)[-1])
                if isinstance(target, dict):
                    merged = _resolve(copy.deepcopy(target))
                    for key, value in node.items():
                        if key != "$ref":
                            merged[key] = _resolve(value)
                    return merged
            return {key: _resolve(value) for key, value in node.items() if key != "$defs"}
        if isinstance(node, list):
            return [_resolve(item) for item in node]
        return node

    resolved = _resolve({k: v for k, v in schema.items() if k != "$defs"})
    return resolved if isinstance(resolved, dict) else {}


class AskUserTool(Tool):
    name_: ClassVar[str] = ASK_USER_TOOL_NAME
    description_: ClassVar[str] = (
        "Pause the agent loop and ask the user one or more questions, then "
        "return the user's answers as the tool result. Each question may offer "
        "options (single- or multi-select, each with an optional description "
        "and an optional ASCII preview) and/or allow a free-text custom answer. "
        "Use sparingly: each call blocks the run until the user responds."
    )
    always_load: ClassVar[bool] = True

    @property
    def name(self) -> str:
        return self.name_

    @property
    def definition(self) -> ToolDefinition:
        raw_schema = _inline_json_schema(AskUserInput.model_json_schema())
        properties = raw_schema.get("properties", {})
        required = raw_schema.get("required", [])
        if not isinstance(properties, dict):
            properties = {}
        if not isinstance(required, list):
            required = []
        return ToolDefinition(
            name=self.name_,
            description=self.description_,
            parameters=ToolParameterSchema(
                properties=properties,
                required=required,
            ),
        )

    async def invoke(
        self,
        context: ToolContext,
        arguments: dict[str, Any],
    ) -> ToolResult:
        payload = AskUserInput.model_validate(arguments)
        raise AskUserPauseRequested(payload)


__all__ = [
    "ASK_USER_HEADER_MAX_LENGTH",
    "ASK_USER_MAX_OPTIONS",
    "ASK_USER_MAX_QUESTIONS",
    "ASK_USER_OPTION_DESCRIPTION_MAX_LENGTH",
    "ASK_USER_OPTION_LABEL_MAX_LENGTH",
    "ASK_USER_PREVIEW_MAX_LENGTH",
    "ASK_USER_QUESTION_MAX_LENGTH",
    "ASK_USER_TOOL_NAME",
    "AskUserAnswer",
    "AskUserInput",
    "AskUserOption",
    "AskUserOutput",
    "AskUserPauseRequested",
    "AskUserQuestion",
    "AskUserTool",
    "_inline_json_schema",
]
