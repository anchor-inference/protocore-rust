# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Resilience contract — native data types, Python Protocol + errors."""
from __future__ import annotations

from collections.abc import Mapping
from enum import StrEnum
from typing import Any, Protocol, runtime_checkable

from protocore._native.contracts.resilience import (
    ResilienceDecision,
    RetryBudgetState,
    TransportCallSpec,
)


class ResilienceErrorClass(StrEnum):
    """Backend-agnostic failure taxonomy (the *what kind* of failure).

    Deliberately small — the union of the recovery-relevant distinctions
    both reference agents converged on, with NO provider/wire specifics.
    The host classifiers (LLM ``FailoverReason``, the transport
    timeout predicate) collapse their rich, wire-format-aware verdicts
    onto exactly one of these neutral classes.
    """

    transient_retryable = "transient_retryable"
    """Transient/flaky failure that may clear on its own — network blip,
    5xx, single-VM hiccup, transport read-timeout. Retryable subject to
    the budget + deadline reserve + idempotency stance."""

    rate_limited = "rate_limited"
    """Provider/host signalled a rate limit (429 / quota / pushback).
    Retryable, and the backoff honours a server-stated reset when one is
    known."""

    timeout_rebuild = "timeout_rebuild"
    """A failure where the right move is to rebuild the client/connection
    before retrying, not re-issue on the same (likely dead) socket."""

    context_overflow = "context_overflow"
    """The request exceeded the model/context window — compress, do not
    failover. Not a transport retry."""

    payload_too_large = "payload_too_large"
    """The request/argument body itself is too large — shrink it (drop
    blocks / chunk the tool call) then retry."""

    deterministic_abort = "deterministic_abort"
    """A deterministic NO — auth/billing/policy-blocked/model-not-found /
    a malformed deterministic 4xx. Retrying unchanged hits the same wall."""

    unknown = "unknown"
    """Unclassifiable. Default-safe: retry once with backoff under the
    budget, then abort."""


RETRYABLE_ERROR_CLASSES: frozenset[ResilienceErrorClass] = frozenset(
    {
        ResilienceErrorClass.transient_retryable,
        ResilienceErrorClass.rate_limited,
        ResilienceErrorClass.timeout_rebuild,
        ResilienceErrorClass.unknown,
    }
)
"""Error classes that are candidate-retryable (still gated by budget,
deadline reserve, and the per-call idempotency stance)."""


class ResilienceAction(StrEnum):
    """The neutral recovery strategy chosen for a classified failure."""

    retry = "retry"
    """Re-attempt the same request immediately (transient, first retries)."""

    backoff_and_retry = "backoff_and_retry"
    """Wait a (jittered, decorrelated) backoff, then retry."""

    rebuild_and_retry = "rebuild_and_retry"
    """Rebuild the client/connection, then retry (timeout_rebuild)."""

    compress_and_retry = "compress_and_retry"
    """Compress/compact the request (context_overflow) then retry."""

    shrink_and_retry = "shrink_and_retry"
    """Shrink the request/argument body (payload_too_large) then retry."""

    finalize_now = "finalize_now"
    """Stop retrying and finalise on best evidence."""

    abort = "abort"
    """No recovery available — surface the failure as terminal."""


class ResilienceError(Exception):
    """Base for universal resilience-layer errors."""


class ToolTransportError(ResilienceError):
    """A tool/VM transport call failed, structurally or transiently.

    ``retry_after_seconds`` carries an optional server-stated reset window in
    seconds from now. An adapter that learned when a rate limit reopens sets it
    here, so the policy can prefer that over a generic jittered backoff for the
    rate-limited class. ``None`` when no reset is known.
    """

    def __init__(
        self,
        message: str = "tool transport error",
        *,
        retry_after_seconds: float | None = None,
    ) -> None:
        super().__init__(message)
        self.retry_after_seconds = retry_after_seconds


class ToolTransportTimeout(ToolTransportError):
    """A tool/VM transport call exceeded its per-call deadline."""


class ToolTransportRetryBudgetExhausted(ToolTransportError):
    """The failure-rate retry budget for this host suppressed a retry.

    The structured give-up raised when the per-host budget runs dry. It carries
    ``finalization_recommended`` so the loop finalises on best evidence rather
    than choosing one more read against a host that is already failing.
    """

    finalization_recommended: bool = True

    def __init__(
        self,
        message: str = "transport retry budget exhausted",
        *,
        host_key: str = "",
        method_class: str = "",
    ) -> None:
        super().__init__(message)
        self.host_key = host_key
        self.method_class = method_class


@runtime_checkable
class ClassifiedLike(Protocol):
    reason: Any
    retryable: bool


@runtime_checkable
class IToolTransport(Protocol):
    async def invoke(self, spec: TransportCallSpec) -> Any: ...


__all__ = [
    "RETRYABLE_ERROR_CLASSES",
    "ClassifiedLike",
    "IToolTransport",
    "ResilienceAction",
    "ResilienceDecision",
    "ResilienceError",
    "ResilienceErrorClass",
    "RetryBudgetState",
    "ToolTransportError",
    "ToolTransportRetryBudgetExhausted",
    "ToolTransportTimeout",
    "TransportCallSpec",
]
