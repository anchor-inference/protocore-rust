# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The default constants provider for tests and the smoke runtime — native."""
from __future__ import annotations

from protocore._native.runtime.runtime_constants import (
    StaticRuntimeConstantsProvider,
    default_runtime_constants,
)

__all__ = ["StaticRuntimeConstantsProvider", "default_runtime_constants"]
