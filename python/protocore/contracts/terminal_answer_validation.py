# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Terminal-answer validation — native."""
from __future__ import annotations

from typing import Any

from protocore._native.contracts.terminal_answer_validation import (
    ALL_RULE_KINDS,
    RULE_KIND_NO_DIRECTORY_REFS,
    RULE_KIND_NO_PSEUDO_REFS,
    RULE_KIND_OUTCOME_ALLOWED_OUTCOMES,
    RULE_KIND_OUTCOME_BLOCKED_REFS,
    RULE_KIND_OUTCOME_REQUIRED_REFS,
    RULE_KIND_REQUIRE_OBSERVED_ONLY,
    TerminalAnswerRefRule,
    TerminalAnswerValidationResult,
    TerminalAnswerValidationSpec,
)

__all__ = [
    "ALL_RULE_KINDS",
    "RULE_KIND_NO_DIRECTORY_REFS",
    "RULE_KIND_NO_PSEUDO_REFS",
    "RULE_KIND_OUTCOME_ALLOWED_OUTCOMES",
    "RULE_KIND_OUTCOME_BLOCKED_REFS",
    "RULE_KIND_OUTCOME_REQUIRED_REFS",
    "RULE_KIND_REQUIRE_OBSERVED_ONLY",
    "TerminalAnswerRefRule",
    "TerminalAnswerValidationResult",
    "TerminalAnswerValidationSpec",
]
