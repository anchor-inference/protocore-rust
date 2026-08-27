# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Universal resilience: classify, then act, over provider and tool transport — native.

The active counterpart to the resilience contracts. Everything here is
backend-agnostic: a backend attaches its own verdict to a failure and this
collapses it onto a neutral class, or falls back on what the message says.

The stance that shapes the rest: an unrecognised structural failure is not
transient. Masking one as transient turns a bug into a retry storm that hides
its own cause, so anything the classifier does not recognise aborts.
"""
from __future__ import annotations

import logging

from protocore._native.runtime.resilience import (
    _MAX_HONOURED_RATE_LIMIT_RESET_SECONDS,
    _RATE_LIMIT_MARKERS,
    _STALE_CONNECTION_MARKERS,
    _TRANSIENT_TIMEOUT_MARKERS,
    _any_marker,
    _classified_verdict,
    _coerce_positive_seconds,
    _maybe_rebuild_transport,
    _PolicyParams,
    _resolve_policy_params,
    ResiliencePolicy,
    TokenBucketRetryBudget,
    classify_transport_error,
    deadline_finalization_reserve_ok,
    decorrelated_jitter_backoff,
    reason_to_error_class,
    resilient_transport_call,
    transport_retry_after_seconds,
)

logger = logging.getLogger(__name__)

__all__ = [
    "ResiliencePolicy",
    "TokenBucketRetryBudget",
    "classify_transport_error",
    "deadline_finalization_reserve_ok",
    "decorrelated_jitter_backoff",
    "logger",
    "reason_to_error_class",
    "resilient_transport_call",
    "transport_retry_after_seconds",
]
