# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Adaptive safety band for provider context-window budgeting — native.

The local prompt-token estimator is never exact, and the band is what learns
the difference. Its value comes off the available output budget; a provider
that refuses a request for overrunning the window widens it, and the wider
value is persisted so the next call starts from it.
"""
from __future__ import annotations

from typing import Protocol

from protocore._native.runtime.adaptive_safety_band import (
    _DEFAULT_HISTORY,
    _DEFAULT_INITIAL,
    _DEFAULT_MAX_BAND,
    _DEFAULT_MIN_BAND,
    _DEFAULT_SAFETY_OVERHEAD,
    _EMA_WEIGHT_NEW,
    _EMA_WEIGHT_PRIOR,
    AdaptiveBandSnapshot,
    AdaptiveSafetyBand,
    NullAdaptiveBandStore,
)


class AdaptiveBandStore(Protocol):
    """Optional persistence backend for adaptive bands.

    A no-op implementation is used by default. A host wires this onto its own
    store so calibration survives a restart and is shared across processes.
    """

    async def get(self, *, provider: str, model: str) -> AdaptiveBandSnapshot | None: ...

    async def put(self, snapshot: AdaptiveBandSnapshot) -> None: ...


__all__ = [
    "_DEFAULT_HISTORY",
    "_DEFAULT_INITIAL",
    "_DEFAULT_MAX_BAND",
    "_DEFAULT_MIN_BAND",
    "_DEFAULT_SAFETY_OVERHEAD",
    "_EMA_WEIGHT_NEW",
    "_EMA_WEIGHT_PRIOR",
    "AdaptiveBandSnapshot",
    "AdaptiveBandStore",
    "AdaptiveSafetyBand",
    "NullAdaptiveBandStore",
]
