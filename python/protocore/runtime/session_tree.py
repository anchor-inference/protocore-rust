# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Fork / clone a session path without mutating the source — native."""
from __future__ import annotations

from protocore._native.runtime.session_tree import (
    SessionBranch,
    clone_session,
    fork_session,
    refuse_tree_when_disabled,
)

__all__ = ["SessionBranch", "clone_session", "fork_session", "refuse_tree_when_disabled"]
