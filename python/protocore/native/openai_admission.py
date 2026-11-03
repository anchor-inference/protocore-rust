# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""The one place the extension needs Python's ``except``.

``OpenAICompatibleProvider._reserve`` turns a ``SpendRefused`` raised by the
admission into a budget failure and lets every other exception through. The
extension cannot read the attributes of an exception without the GIL, so the
refusal is caught here, in the task that awaits ``reserve``, and handed back
as data; any other exception, and a cancellation, leave this coroutine as they
are.
"""
from __future__ import annotations

from typing import Any

from protocore.providers.spend import SpendRefused


async def reserve(admission: Any, estimate: Any) -> tuple[Any, ...]:
    try:
        return ("reserved", await admission.reserve(estimate))
    except SpendRefused as refused:
        return ("refused", refused.message, refused.retry_after_seconds)
