# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""``build_in_memory_runtime`` — every adapter a test needs, wired — native.

A loop test starts here::

    runtime = build_in_memory_runtime()
    runtime.llm.queue_response(text="hi")

No host dependency anywhere in it.
"""
from __future__ import annotations

from protocore._native.tests_support.runtime import (
    InMemoryRuntime,
    build_in_memory_runtime,
)
from protocore.contracts.runtime_constants import RuntimeConstants
from protocore.events import EventBus
from protocore.runtime.runtime_constants import StaticRuntimeConstantsProvider
from protocore.tests_support.adapters import (
    InMemoryAgentDispatch,
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemoryRunStore,
    InMemorySearchIndex,
    InMemorySessionStore,
    InMemorySkillStore,
    InMemoryTodoStorage,
    InMemoryToolRegistry,
)

__all__ = ["InMemoryRuntime", "build_in_memory_runtime"]
