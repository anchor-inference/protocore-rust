# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Published path protection for Write/Edit/Bash — native.

A deny is a tool error, not a crash.
"""
from __future__ import annotations

import re

from protocore._native.runtime.path_policy import (
    _globs,
    deny_reason,
    foreign_user_path,
    paths_in_command,
)

# What separates one path from the next in a shell command. The command is
# walked natively; this is the same splitter as a Python object.
_COMMAND_SPLIT = re.compile(r"[\s;|&<>()`]+")

__all__ = [
    "_COMMAND_SPLIT",
    "_globs",
    "deny_reason",
    "foreign_user_path",
    "paths_in_command",
]
