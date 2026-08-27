# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Split a tool result into model content and reader details — native."""
from __future__ import annotations

from protocore._native.runtime.tool_result_split import llm_content_only, split_result

__all__ = ["llm_content_only", "split_result"]
