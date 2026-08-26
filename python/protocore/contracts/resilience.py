# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
"""Resilience contract — native data types, Python Protocol + errors."""
from __future__ import annotations

from typing import Any, Protocol, runtime_checkable

from protocore._native.contracts.resilience import (
    RETRYABLE_ERROR_CLASSES,
    ResilienceDecision,
    RetryBudgetState,
    TransportCallSpec,
)
from protocore._native.contracts.resilience import (
    ResilienceAction as _NativeResilienceAction,
)
from protocore._native.contracts.resilience import (
    ResilienceErrorClass as _NativeResilienceErrorClass,
)


class _ErrorClassMeta(type):
    def __iter__(cls):
        native = _NativeResilienceErrorClass
        return iter(
            (
                native.transient_retryable,
                native.rate_limited,
                native.timeout_rebuild,
                native.context_overflow,
                native.payload_too_large,
                native.deterministic_abort,
                native.unknown,
            )
        )

    def __call__(cls, value):
        return _NativeResilienceErrorClass(value)

    def __instancecheck__(cls, instance):
        return isinstance(instance, _NativeResilienceErrorClass)


class ResilienceErrorClass(metaclass=_ErrorClassMeta):
    transient_retryable = _NativeResilienceErrorClass.transient_retryable
    rate_limited = _NativeResilienceErrorClass.rate_limited
    timeout_rebuild = _NativeResilienceErrorClass.timeout_rebuild
    context_overflow = _NativeResilienceErrorClass.context_overflow
    payload_too_large = _NativeResilienceErrorClass.payload_too_large
    deterministic_abort = _NativeResilienceErrorClass.deterministic_abort
    unknown = _NativeResilienceErrorClass.unknown


class _ActionMeta(type):
    def __iter__(cls):
        native = _NativeResilienceAction
        return iter(
            (
                native.retry,
                native.backoff_and_retry,
                native.rebuild_and_retry,
                native.compress_and_retry,
                native.shrink_and_retry,
                native.finalize_now,
                native.abort,
            )
        )

    def __call__(cls, value):
        return _NativeResilienceAction(value)

    def __instancecheck__(cls, instance):
        return isinstance(instance, _NativeResilienceAction)


class ResilienceAction(metaclass=_ActionMeta):
    retry = _NativeResilienceAction.retry
    backoff_and_retry = _NativeResilienceAction.backoff_and_retry
    rebuild_and_retry = _NativeResilienceAction.rebuild_and_retry
    compress_and_retry = _NativeResilienceAction.compress_and_retry
    shrink_and_retry = _NativeResilienceAction.shrink_and_retry
    finalize_now = _NativeResilienceAction.finalize_now
    abort = _NativeResilienceAction.abort


class ResilienceError(Exception):
    """Base for universal resilience-layer errors."""


class ToolTransportError(ResilienceError):
    """Neutral transport failure."""

    def __init__(
        self,
        message: str = "transport error",
        *,
        retry_after_seconds: float | None = None,
    ) -> None:
        super().__init__(message)
        self.retry_after_seconds = retry_after_seconds


class ToolTransportTimeout(ToolTransportError):
    """A tool/VM transport call exceeded its per-call deadline."""


class ToolTransportRetryBudgetExhausted(ToolTransportError):
    """The failure-rate retry budget for this host suppressed a retry."""

    finalization_recommended: bool = True

    def __init__(
        self,
        message: str = "transport retry budget exhausted",
        *,
        host_key: str = "",
        method_class: str = "",
        retry_after_seconds: float | None = None,
    ) -> None:
        super().__init__(message, retry_after_seconds=retry_after_seconds)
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
