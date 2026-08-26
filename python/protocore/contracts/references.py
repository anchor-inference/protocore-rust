# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Evidence-ref canonicalization — native RFC-3986 projection."""
from __future__ import annotations

from protocore._native.contracts.references import SUBLOCATOR_RE, normalize_ref

__all__ = ["SUBLOCATOR_RE", "normalize_ref"]
