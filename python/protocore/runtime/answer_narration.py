# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The leading process narration on a delegating leader's answer — native."""
from __future__ import annotations

import re
from typing import Final

from protocore._native.runtime.answer_narration import (
    ACT_1SG_PATTERN as _ACT_1SG_PATTERN_SOURCE,
    DELIVERABLE_PATTERN as _DELIVERABLE_PATTERN_SOURCE,
    DONE_PATTERN as _DONE_PATTERN_SOURCE,
    ENOUGH_PATTERN as _ENOUGH_PATTERN_SOURCE,
    INTENT_VERB_PATTERN as _INTENT_VERB_PATTERN_SOURCE,
    MATERIAL_PATTERN as _MATERIAL_PATTERN_SOURCE,
    PRESENTATIVE_PATTERN as _PRESENTATIVE_PATTERN_SOURCE,
    PURPOSE_PATTERN as _PURPOSE_PATTERN_SOURCE,
    SELF_PATTERN as _SELF_PATTERN_SOURCE,
    _MAX_INTENT_SENTENCE_CHARS,
    _MAX_STATE_SENTENCE_CHARS,
    _is_intent,
    _is_state,
    NarrationSpan,
    leading_narration_span,
)

# Where one sentence ends and the next begins. This one is stated here rather
# than read from the native side: it is written with a look-behind, which the
# engine the runtime matches with does not have, so the runtime splits by
# scanning for the same terminal punctuation instead.
_SENTENCE_END: Final = re.compile(r"(?<=[.!?…])[ \t]+")

# What each half of the narration shape is recognised by, compiled on both
# sides from the same text. The recognition itself is native; a caller that
# wants to ask one of these directly — why was this sentence taken as
# narration? — gets a real compiled pattern.
_SELF: Final = re.compile(_SELF_PATTERN_SOURCE, re.IGNORECASE)
_ENOUGH: Final = re.compile(_ENOUGH_PATTERN_SOURCE, re.IGNORECASE)
_MATERIAL: Final = re.compile(_MATERIAL_PATTERN_SOURCE, re.IGNORECASE)
_DONE: Final = re.compile(_DONE_PATTERN_SOURCE, re.IGNORECASE)
_ACT_1SG: Final = re.compile(_ACT_1SG_PATTERN_SOURCE, re.IGNORECASE)
_INTENT_VERB: Final = re.compile(_INTENT_VERB_PATTERN_SOURCE, re.IGNORECASE)
_PURPOSE: Final = re.compile(_PURPOSE_PATTERN_SOURCE, re.IGNORECASE)
_DELIVERABLE: Final = re.compile(_DELIVERABLE_PATTERN_SOURCE, re.IGNORECASE)
_PRESENTATIVE: Final = re.compile(_PRESENTATIVE_PATTERN_SOURCE, re.IGNORECASE)

__all__ = [
    "_ACT_1SG",
    "_DELIVERABLE",
    "_DONE",
    "_ENOUGH",
    "_INTENT_VERB",
    "_MATERIAL",
    "_MAX_INTENT_SENTENCE_CHARS",
    "_MAX_STATE_SENTENCE_CHARS",
    "_PRESENTATIVE",
    "_PURPOSE",
    "_SELF",
    "_SENTENCE_END",
    "NarrationSpan",
    "_is_intent",
    "_is_state",
    "leading_narration_span",
]
