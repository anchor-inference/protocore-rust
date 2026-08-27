# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Published path protection for Write/Edit/Bash — native.

A deny is a tool error, not a crash.
"""
from __future__ import annotations

from protocore._native.runtime.path_policy import (
    deny_reason,
    foreign_user_path,
    paths_in_command,
)

__all__ = ["deny_reason", "foreign_user_path", "paths_in_command"]
