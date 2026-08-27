# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Convenience re-export from :mod:`protocore.tests_support`.

Real implementations live in :mod:`protocore.tests_support`. This module
gives consumers a shorter import path
(``from protocore.testing import build_in_memory_runtime``).
"""
from __future__ import annotations

from protocore.tests_support import (
    InMemoryAgentDispatch,
    InMemoryBlobStore,
    InMemoryEventStream,
    InMemoryHookManager,
    InMemoryLLMProvider,
    InMemoryRunStore,
    InMemoryRuntime,
    InMemorySearchIndex,
    InMemorySessionStore,
    InMemorySkillStore,
    InMemoryTodoStorage,
    InMemoryToolRegistry,
    build_in_memory_runtime,
)

__all__ = [
    "InMemoryAgentDispatch",
    "InMemoryBlobStore",
    "InMemoryEventStream",
    "InMemoryHookManager",
    "InMemoryLLMProvider",
    "InMemoryRunStore",
    "InMemoryRuntime",
    "InMemorySearchIndex",
    "InMemorySessionStore",
    "InMemorySkillStore",
    "InMemoryTodoStorage",
    "InMemoryToolRegistry",
    "build_in_memory_runtime",
]
