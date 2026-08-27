# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Universal terminal-answer payload normalization — native.

A terminal answer is plain text destined for a string grader, so an entity
encoding of that text is an artifact of the way it travelled rather than
anything the model meant. The transform is a single-pass unescape: one escape
on the way in, one unescape on the way out.
"""
from __future__ import annotations

from protocore._native.runtime.terminal_payload_normalize import normalize_terminal_text

__all__ = ["normalize_terminal_text"]
