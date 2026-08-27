# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Low-cardinality span names; high-cardinality ids stay attributes — native."""
from __future__ import annotations

from typing import Any

from protocore._native.runtime.telemetry import (
    SPAN_NAMES,
    Span,
    is_prometheus_safe_label,
    mark_recovery,
    start_span,
)

__all__ = [
    "SPAN_NAMES",
    "Span",
    "is_prometheus_safe_label",
    "mark_recovery",
    "start_span",
]
