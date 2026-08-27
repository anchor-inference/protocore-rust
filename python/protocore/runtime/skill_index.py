# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The skill catalogue block — native."""
from __future__ import annotations

from collections.abc import Awaitable, Callable

from protocore._native.runtime.skill_index import (
    SYSTEM_REMINDER_HEADER,
    _wrap,
    derive_skill_index_budget_tokens,
    render_skills_catalog,
)

TokenCounter = Callable[[str], Awaitable[int]]

__all__ = [
    "SYSTEM_REMINDER_HEADER",
    "TokenCounter",
    "_wrap",
    "derive_skill_index_budget_tokens",
    "render_skills_catalog",
]
