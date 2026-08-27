# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Per-agent workspace read deduplication — native.

Re-reading the same file adds the whole payload to the transcript every time,
and a few rounds of that outgrow the window. A repeat read whose content hash
matches is answered "unchanged" with no content, so history grows by a constant
per re-read instead of by a constant times the payload.
"""
from __future__ import annotations

from protocore._native.runtime.read_dedup_cache import (
    _DEFAULT_MAX_ENTRIES,
    _DEFAULT_TTL_SECONDS,
    _NO_CAPABILITY,
    _build_cache_key,
    _ReadCacheEntry,
    ReadDedupCache,
    make_capability_fingerprint,
    make_dedup_key,
)

#: A capability fingerprint: the permission scope and the capability set.
CapabilityFingerprint = tuple[str, frozenset[str]]

__all__ = [
    "_DEFAULT_MAX_ENTRIES",
    "_DEFAULT_TTL_SECONDS",
    "_NO_CAPABILITY",
    "CapabilityFingerprint",
    "ReadDedupCache",
    "_ReadCacheEntry",
    "_build_cache_key",
    "make_capability_fingerprint",
    "make_dedup_key",
]
