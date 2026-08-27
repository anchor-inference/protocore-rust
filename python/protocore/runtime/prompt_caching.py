# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Prompt-caching breakpoint placement — native."""
from __future__ import annotations

from protocore._native.runtime.prompt_caching import MAX_BREAKPOINTS, apply_system_and_3

__all__ = ["MAX_BREAKPOINTS", "apply_system_and_3"]
