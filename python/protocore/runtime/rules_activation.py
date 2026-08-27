# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Directory-scoped instruction files, activated on touch — native."""
from __future__ import annotations

from protocore._native.runtime.rules_activation import (
    HIDDEN_PREFIX,
    _as_path_body,
    RuleFile,
    activate_on_filesystem_touch,
    ancestor_rule_paths,
    bodies_for_prompt,
    classify_rule_origin,
    discover_agents_md,
    is_trusted,
    skip_dir,
)

__all__ = [
    "HIDDEN_PREFIX",
    "RuleFile",
    "_as_path_body",
    "activate_on_filesystem_touch",
    "ancestor_rule_paths",
    "bodies_for_prompt",
    "classify_rule_origin",
    "discover_agents_md",
    "is_trusted",
    "skip_dir",
]
