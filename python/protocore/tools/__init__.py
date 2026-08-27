# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Tool decorator helpers plus the tools core itself defines.

Concrete adapter tools live in a host; core owns the ``Tool`` ABC, the
``@tool`` helper, and the small set of tools whose entire surface is the
protocol contract — ``AskUser``, which pauses the loop, and the three memory
verbs, whose store is itself a core contract.
"""
from __future__ import annotations

from protocore.tools.ask_user import (
    ASK_USER_TOOL_NAME,
    AskUserInput,
    AskUserOutput,
    AskUserPauseRequested,
    AskUserTool,
)
from protocore.tools.decorator import tool
from protocore.tools.memory import (
    FORGET_TOOL_NAME,
    MEMORY_TOOL_NAMES,
    RECALL_TOOL_NAME,
    REMEMBER_TOOL_NAME,
    ForgetInput,
    ForgetTool,
    RecallInput,
    RecallTool,
    RememberInput,
    RememberTool,
    build_memory_tools,
)

__all__ = [
    "ASK_USER_TOOL_NAME",
    "FORGET_TOOL_NAME",
    "MEMORY_TOOL_NAMES",
    "RECALL_TOOL_NAME",
    "REMEMBER_TOOL_NAME",
    "AskUserInput",
    "AskUserOutput",
    "AskUserPauseRequested",
    "AskUserTool",
    "ForgetInput",
    "ForgetTool",
    "RecallInput",
    "RecallTool",
    "RememberInput",
    "RememberTool",
    "build_memory_tools",
    "tool",
]
