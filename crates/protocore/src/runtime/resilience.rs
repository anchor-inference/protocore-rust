// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/resilience.py @ 5e0f073.
//!
//! The universal classify-then-act layer over a tool or VM transport:
//! neutral classification of a failure, the decorrelated-jitter backoff,
//! the deadline reserve, the policy that turns a classified failure into a
//! [`ResilienceDecision`], and the retry loop around a transport.
//!
//! Everything that reads a host's object is behind a trait, so the pure
//! decisions stay here and a binding answers the questions the reference
//! asks of its objects (`isinstance`, `str(exc).lower()`, `getattr(exc,
//! "classified")`, `float(...)`) in the reference's order:
//!
//! * [`FailureView`] - one raised failure, read for
//!   [`classify_transport_error`] and [`transport_retry_after_seconds`];
//! * [`TransportHost`] - the transport, the budget, the clock, the observer
//!   and the sleep of one [`resilient_transport_call`].
//!
//! The randomness of the backoff is the caller's `uniform(lo, hi)`: the
//! reference draws with `rng.uniform` (or the module `random`), and a
//! binding that must reproduce a seeded `random.Random` draws there.

use futures::future::BoxFuture;

use crate::contracts::resilience::{
    RETRYABLE_ERROR_CLASSES, ResilienceAction, ResilienceDecision, ResilienceErrorClass,
};
use crate::contracts::runtime_constants::LoopConstants;

/// The logger of the reference module.
pub const LOGGER: &str = "protocore.runtime.resilience";

/// `_TRANSIENT_TIMEOUT_MARKERS` (`resilience.py:77`).
pub const TRANSIENT_TIMEOUT_MARKERS: &[&str] = &[
    "deadline exceeded",
    "deadline_exceeded",
    "timed out",
    "timeout",
    "temporarily unavailable",
    "unavailable",
    "read timed out",
    "body read timed out",
];

/// `_STALE_CONNECTION_MARKERS` (`resilience.py:95`).
pub const STALE_CONNECTION_MARKERS: &[&str] = &[
    "connection reset",
    "connection aborted",
    "broken pipe",
    "econnreset",
    "epipe",
];

/// `_RATE_LIMIT_MARKERS` (`resilience.py:103`).
pub const RATE_LIMIT_MARKERS: &[&str] = &[
    "rate limit",
    "rate_limit",
    "too many requests",
    "resource_exhausted",
    "throttl",
    "retry in",
    "resets at",
];

/// `_MAX_HONOURED_RATE_LIMIT_RESET_SECONDS` (`resilience.py:123`): a sanity
/// bound on an honoured server-stated reset (one hour), never a cap of a
/// real rate-limit window.
pub const MAX_HONOURED_RATE_LIMIT_RESET_SECONDS: f64 = 3600.0;

/// `_LLM_REASON_TO_CLASS` (`resilience.py:129`), in the reference's order.
pub const LLM_REASON_TO_CLASS: &[(&str, ResilienceErrorClass)] = &[
    ("rate_limit", ResilienceErrorClass::RateLimited),
    ("long_context_tier", ResilienceErrorClass::ContextOverflow),
    ("overloaded", ResilienceErrorClass::TransientRetryable),
    ("server_error", ResilienceErrorClass::TransientRetryable),
    ("timeout", ResilienceErrorClass::TimeoutRebuild),
    ("connection", ResilienceErrorClass::TimeoutRebuild),
    ("context_overflow", ResilienceErrorClass::ContextOverflow),
    ("payload_too_large", ResilienceErrorClass::PayloadTooLarge),
    ("image_too_large", ResilienceErrorClass::PayloadTooLarge),
    ("auth", ResilienceErrorClass::DeterministicAbort),
    ("auth_permanent", ResilienceErrorClass::DeterministicAbort),
    ("billing", ResilienceErrorClass::DeterministicAbort),
    ("budget", ResilienceErrorClass::DeterministicAbort),
    ("model_not_found", ResilienceErrorClass::DeterministicAbort),
    (
        "provider_policy_blocked",
        ResilienceErrorClass::DeterministicAbort,
    ),
    ("format_error", ResilienceErrorClass::DeterministicAbort),
    (
        "thinking_signature",
        ResilienceErrorClass::TransientRetryable,
    ),
    (
        "oauth_long_context_beta_forbidden",
        ResilienceErrorClass::DeterministicAbort,
    ),
    (
        "llama_cpp_grammar_pattern",
        ResilienceErrorClass::DeterministicAbort,
    ),
    ("unknown", ResilienceErrorClass::Unknown),
];

/// `_RETRY_ACTION_FOR_CLASS` (`resilience.py:497`): the action of a
/// permitted retry, per class.
pub const RETRY_ACTION_FOR_CLASS: &[(ResilienceErrorClass, ResilienceAction)] = &[
    (
        ResilienceErrorClass::TransientRetryable,
        ResilienceAction::BackoffAndRetry,
    ),
    (
        ResilienceErrorClass::RateLimited,
        ResilienceAction::BackoffAndRetry,
    ),
    (
        ResilienceErrorClass::TimeoutRebuild,
        ResilienceAction::RebuildAndRetry,
    ),
    (
        ResilienceErrorClass::ContextOverflow,
        ResilienceAction::CompressAndRetry,
    ),
    (
        ResilienceErrorClass::PayloadTooLarge,
        ResilienceAction::ShrinkAndRetry,
    ),
    (
        ResilienceErrorClass::Unknown,
        ResilienceAction::BackoffAndRetry,
    ),
];

/// The message of `resilient_transport_call` when its loop ends with no
/// error to raise again (`resilience.py:994`).
pub const EXHAUSTED_WITH_NO_ERROR: &str = "resilient_transport_call exhausted with no error";

/// The reason a finalizing give-up names when the decision has none
/// (`decision.reason_detail or "finalize"`, `resilience.py:919`).
pub const FINALIZE_REASON: &str = "finalize";

/// The warning of a rebuild hook that raised (`resilience.py:788`).
pub const REBUILD_FAILED_WARNING: &str = "resilient_transport_call transport.rebuild() raised; retrying on the existing transport (rebuild is best-effort)";

/// The warning of an attempt observer that raised (`resilience.py:910`).
pub const OBSERVER_FAILED_WARNING: &str =
    "resilient_transport_call on_attempt observer raised; ignoring (telemetry is best-effort)";

// --- classification ----------------------------------------------------------

/// A host's reason, as `getattr(reason, "value", reason)` reads it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ReasonValue {
    /// A `str` (a `StrEnum` member's value included).
    Str(String),
    /// Anything else.
    Other,
}

/// `reason_to_error_class(reason)` (`resilience.py:155`) over the reason's
/// value: a string the table does not know, and anything that is not a
/// string, is `unknown`.
pub fn reason_to_error_class(value: &ReasonValue) -> ResilienceErrorClass {
    match value {
        ReasonValue::Str(s) => reason_str_to_error_class(s),
        ReasonValue::Other => ResilienceErrorClass::Unknown,
    }
}

/// The table lookup of [`reason_to_error_class`] for a string.
pub fn reason_str_to_error_class(value: &str) -> ResilienceErrorClass {
    LLM_REASON_TO_CLASS
        .iter()
        .find(|(k, _)| *k == value)
        .map_or(ResilienceErrorClass::Unknown, |(_, c)| *c)
}

/// `_coerce_positive_seconds` (`resilience.py:177`) after `float(value)`:
/// `None` stays `None`, a value that is not above zero is `None`. A NaN is
/// not `<= 0.0`, so it passes, as in the reference.
pub fn coerce_positive_seconds(value: Option<f64>) -> Option<f64> {
    let seconds = value?;
    if seconds <= 0.0 {
        return None;
    }
    Some(seconds)
}

/// `_any_marker` (`resilience.py:287`).
pub fn any_marker(haystack: &str, markers: &[&str]) -> bool {
    markers.iter().any(|m| haystack.contains(m))
}

/// The neutral classes of a raised failure that the classifier tells apart
/// structurally (`isinstance`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureKind {
    /// `ToolTransportRetryBudgetExhausted`.
    RetryBudgetExhausted,
    /// `ToolTransportTimeout`.
    TransportTimeout,
    /// Another `ToolTransportError`.
    TransportError,
    /// The stdlib `ConnectionError` family.
    ConnectionError,
    /// The stdlib `TimeoutError` (not a `ConnectionError`).
    TimeoutError,
    /// Anything else.
    Other,
}

/// One raised failure, as [`classify_transport_error`] and
/// [`transport_retry_after_seconds`] read it. The reading methods may fail
/// the way the host's reading does (a property that raises); the error is
/// the caller's.
pub trait FailureView {
    /// What reading the failure may raise.
    type Error;

    /// The most derived of the [`FailureKind`]s the failure is an instance
    /// of, checked in the reference's order.
    fn kind(&self) -> FailureKind;

    /// `str(exc).lower()`.
    fn message_lower(&mut self) -> Result<String, Self::Error>;

    /// `getattr(getattr(exc, "classified", None), "reason", None)`, read as
    /// a reason value: `None` when there is no verdict or its reason is
    /// `None`.
    fn verdict_reason(&mut self) -> Result<Option<ReasonValue>, Self::Error>;

    /// `float(getattr(exc, "retry_after_seconds", None))` as
    /// `_coerce_positive_seconds` reads it before the sign check: `None`
    /// for a missing value, `None`, a `bool`, or what `float()` refuses
    /// with `TypeError`/`ValueError`.
    fn retry_after_attr(&mut self) -> Result<Option<f64>, Self::Error>;

    /// The same of the verdict: `None` when there is no verdict, otherwise
    /// `Some` of its `retry_after_seconds` read as [`Self::retry_after_attr`].
    fn verdict_retry_after_attr(&mut self) -> Result<Option<Option<f64>>, Self::Error>;
}

/// `classify_transport_error(exc)` (`resilience.py:217`).
pub fn classify_transport_error<V: FailureView + ?Sized>(
    exc: &mut V,
) -> Result<ResilienceErrorClass, V::Error> {
    let kind = exc.kind();
    if kind == FailureKind::RetryBudgetExhausted {
        // Already a give-up: `unknown`, so the policy finalises.
        return Ok(ResilienceErrorClass::Unknown);
    }
    if kind == FailureKind::TransportTimeout {
        let message = exc.message_lower()?;
        if any_marker(&message, STALE_CONNECTION_MARKERS) {
            return Ok(ResilienceErrorClass::TimeoutRebuild);
        }
        return Ok(ResilienceErrorClass::TransientRetryable);
    }

    if let Some(reason) = exc.verdict_reason()? {
        return Ok(reason_to_error_class(&reason));
    }

    let message = exc.message_lower()?;
    if kind == FailureKind::TransportError {
        if any_marker(&message, RATE_LIMIT_MARKERS) {
            return Ok(ResilienceErrorClass::RateLimited);
        }
        if any_marker(&message, STALE_CONNECTION_MARKERS) {
            return Ok(ResilienceErrorClass::TimeoutRebuild);
        }
        if any_marker(&message, TRANSIENT_TIMEOUT_MARKERS) {
            return Ok(ResilienceErrorClass::TransientRetryable);
        }
        return Ok(ResilienceErrorClass::DeterministicAbort);
    }

    match kind {
        FailureKind::ConnectionError => return Ok(ResilienceErrorClass::TimeoutRebuild),
        FailureKind::TimeoutError => return Ok(ResilienceErrorClass::TransientRetryable),
        _ => {}
    }

    if any_marker(&message, RATE_LIMIT_MARKERS) {
        return Ok(ResilienceErrorClass::RateLimited);
    }
    if any_marker(&message, STALE_CONNECTION_MARKERS) {
        return Ok(ResilienceErrorClass::TimeoutRebuild);
    }
    if any_marker(&message, TRANSIENT_TIMEOUT_MARKERS) {
        return Ok(ResilienceErrorClass::TransientRetryable);
    }
    Ok(ResilienceErrorClass::DeterministicAbort)
}

/// `transport_retry_after_seconds(exc)` (`resilience.py:194`): the error's
/// own hint wins over the verdict's.
pub fn transport_retry_after_seconds<V: FailureView + ?Sized>(
    exc: &mut V,
) -> Result<Option<f64>, V::Error> {
    if let Some(direct) = coerce_positive_seconds(exc.retry_after_attr()?) {
        return Ok(Some(direct));
    }
    match exc.verdict_retry_after_attr()? {
        Some(value) => Ok(coerce_positive_seconds(value)),
        None => Ok(None),
    }
}

// --- backoff and the deadline reserve ------------------------------------------

/// `decorrelated_jitter_backoff` (`resilience.py:296`): the next delay of
/// AWS decorrelated jitter, drawn with `uniform(lower, upper)`. The first
/// retry seeds the window from `base`; `attempt < 1` or `base <= 0` never
/// sleeps (and never draws).
pub fn decorrelated_jitter_backoff<E>(
    attempt: i64,
    base_seconds: f64,
    max_seconds: f64,
    previous_delay: f64,
    uniform: &mut dyn FnMut(f64, f64) -> Result<f64, E>,
) -> Result<f64, E> {
    if attempt < 1 || base_seconds <= 0.0 {
        return Ok(0.0);
    }
    let ceiling = if max_seconds > 0.0 {
        max_seconds
    } else {
        base_seconds
    };
    let effective_previous = if previous_delay > 0.0 {
        previous_delay
    } else {
        base_seconds
    };
    let upper = py_min(py_max(base_seconds, effective_previous * 3.0), ceiling);
    let lower = py_min(base_seconds, upper);
    let delay = uniform(lower, upper)?;
    Ok(py_max(0.0, py_min(delay, ceiling)))
}

/// Python's `max(a, b)` of two floats: `a` unless `b > a` (a NaN in `b`
/// loses, a NaN in `a` wins), the first of equals.
fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// Python's `min(a, b)` of two floats: `a` unless `b < a`.
fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// Python's `random.uniform(a, b)` over a draw `r` of `random()` in `[0, 1)`.
pub fn uniform_of(a: f64, b: f64, r: f64) -> f64 {
    a + (b - a) * r
}

/// `deadline_finalization_reserve_ok` (`resilience.py:453`): `None` is an
/// untracked budget (inert), a tracked budget at or below zero refuses.
pub fn deadline_finalization_reserve_ok(
    remaining_seconds: Option<f64>,
    reserve_seconds: f64,
    next_attempt_cost_seconds: f64,
) -> bool {
    let Some(remaining) = remaining_seconds else {
        return true;
    };
    if remaining <= 0.0 {
        return false;
    }
    (remaining - py_max(0.0, next_attempt_cost_seconds)) >= py_max(0.0, reserve_seconds)
}

// --- the policy -----------------------------------------------------------------

/// `_PolicyParams` (`resilience.py:507`): the resolved knobs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PolicyParams {
    /// Whether retries are on.
    pub enabled: bool,
    /// The first backoff, in seconds.
    pub backoff_base_seconds: f64,
    /// The longest backoff, in seconds.
    pub backoff_max_seconds: f64,
    /// Time kept free before the deadline, in seconds.
    pub deadline_reserve_seconds: f64,
}

impl PolicyParams {
    /// `_resolve_policy_params(None)`: everything off.
    pub const DISABLED: PolicyParams = PolicyParams {
        enabled: false,
        backoff_base_seconds: 0.0,
        backoff_max_seconds: 0.0,
        deadline_reserve_seconds: 0.0,
    };

    /// `_resolve_policy_params(rc)` (`resilience.py:517`) of the crate's
    /// constants: `float(x or 0.0)`, so a NaN stays a NaN.
    pub fn from_rc(rc: Option<&LoopConstants>) -> Self {
        let Some(rc) = rc else {
            return Self::DISABLED;
        };
        let or_zero = |v: f64| if v == 0.0 { 0.0 } else { v };
        PolicyParams {
            enabled: rc.resilience_enabled,
            backoff_base_seconds: or_zero(rc.resilience_backoff_base_seconds),
            backoff_max_seconds: or_zero(rc.resilience_backoff_max_seconds),
            deadline_reserve_seconds: or_zero(rc.resilience_deadline_reserve_seconds),
        }
    }
}

/// The arguments of `ResiliencePolicy.decide` (`resilience.py:560`) but the
/// randomness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecideArgs {
    /// What kind of failure it was.
    pub error_class: ResilienceErrorClass,
    /// Whether the call may be repeated safely.
    pub idempotent: bool,
    /// 1-based: the attempt that just failed.
    pub attempt: i64,
    /// At most this many attempts.
    pub max_attempts: i64,
    /// The time left before the deadline, in seconds.
    pub remaining_seconds: Option<f64>,
    /// The next call's timeout, in seconds.
    pub next_call_timeout_seconds: f64,
    /// The previous backoff, in seconds.
    pub previous_backoff_seconds: f64,
    /// When the server's limit resets, in seconds, if it said.
    pub server_reset_seconds: Option<f64>,
    /// Whether the retry budget suppresses a retry.
    pub budget_suppressed: bool,
}

impl DecideArgs {
    /// The reference's defaults for everything after `max_attempts`.
    pub fn new(
        error_class: ResilienceErrorClass,
        idempotent: bool,
        attempt: i64,
        max_attempts: i64,
    ) -> Self {
        DecideArgs {
            error_class,
            idempotent,
            attempt,
            max_attempts,
            remaining_seconds: None,
            next_call_timeout_seconds: 0.0,
            previous_backoff_seconds: 0.0,
            server_reset_seconds: None,
            budget_suppressed: false,
        }
    }
}

fn decision(
    error_class: ResilienceErrorClass,
    action: ResilienceAction,
    retryable: bool,
    finalization_recommended: bool,
    reason_detail: &str,
) -> ResilienceDecision {
    ResilienceDecision {
        error_class,
        action,
        retryable,
        backoff_seconds: 0.0,
        finalization_recommended,
        reason_detail: reason_detail.to_owned(),
    }
}

/// `ResiliencePolicy` (`resilience.py:539`): a pure decision-maker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResiliencePolicy {
    params: PolicyParams,
}

impl ResiliencePolicy {
    /// A policy of `params`.
    pub fn new(params: PolicyParams) -> Self {
        ResiliencePolicy { params }
    }

    /// `ResiliencePolicy(rc=rc)`.
    pub fn from_rc(rc: Option<&LoopConstants>) -> Self {
        Self::new(PolicyParams::from_rc(rc))
    }

    /// Its knobs.
    pub fn params(&self) -> &PolicyParams {
        &self.params
    }

    /// `policy.enabled`.
    pub fn enabled(&self) -> bool {
        self.params.enabled
    }

    /// `policy.decide(...)` (`resilience.py:560`): `uniform` draws the
    /// jitter, and is called only when a backoff is computed.
    pub fn decide<E>(
        &self,
        args: &DecideArgs,
        uniform: &mut dyn FnMut(f64, f64) -> Result<f64, E>,
    ) -> Result<ResilienceDecision, E> {
        let p = &self.params;
        let class = args.error_class;

        // A structural failure surfaces unchanged, even when disabled
        // (`resilience.py:615`).
        if class == ResilienceErrorClass::DeterministicAbort {
            return Ok(decision(
                class,
                ResilienceAction::Abort,
                false,
                false,
                "deterministic",
            ));
        }

        // `resilience_enabled` is enforced here (`resilience.py:632`).
        if !p.enabled {
            return Ok(decision(
                class,
                ResilienceAction::FinalizeNow,
                false,
                true,
                "resilience_disabled",
            ));
        }

        let retry_action = RETRY_ACTION_FOR_CLASS
            .iter()
            .find(|(c, _)| *c == class)
            .map_or(ResilienceAction::BackoffAndRetry, |(_, a)| *a);

        // Compress / shrink are the caller's (`resilience.py:650`).
        if matches!(
            class,
            ResilienceErrorClass::ContextOverflow | ResilienceErrorClass::PayloadTooLarge
        ) {
            return Ok(decision(class, retry_action, true, false, class.as_str()));
        }

        if !RETRYABLE_ERROR_CLASSES.contains(&class) {
            return Ok(decision(
                class,
                ResilienceAction::Abort,
                false,
                false,
                class.as_str(),
            ));
        }

        // Classify, never retry a mutation (`resilience.py:675`).
        if !args.idempotent {
            return Ok(decision(
                class,
                ResilienceAction::FinalizeNow,
                false,
                true,
                "non_idempotent_no_retry",
            ));
        }

        if args.attempt >= args.max_attempts {
            return Ok(decision(
                class,
                ResilienceAction::FinalizeNow,
                false,
                true,
                "attempts_exhausted",
            ));
        }

        if args.budget_suppressed {
            return Ok(decision(
                class,
                ResilienceAction::FinalizeNow,
                false,
                true,
                "retry_budget_exhausted",
            ));
        }

        // The candidate backoff before the reserve check (`resilience.py:709`).
        let mut backoff = decorrelated_jitter_backoff(
            args.attempt,
            p.backoff_base_seconds,
            p.backoff_max_seconds,
            args.previous_backoff_seconds,
            uniform,
        )?;

        // A server-stated reset, only for `rate_limited`, taken verbatim
        // under the sanity bound (`resilience.py:727`).
        if class == ResilienceErrorClass::RateLimited
            && let Some(reset) = args.server_reset_seconds
            && reset > 0.0
        {
            let honoured = py_min(reset, MAX_HONOURED_RATE_LIMIT_RESET_SECONDS);
            backoff = py_max(backoff, honoured);
        }

        // The deadline reserve against backoff + the next call's timeout
        // (`resilience.py:742`).
        let next_attempt_cost = backoff + py_max(0.0, args.next_call_timeout_seconds);
        if !deadline_finalization_reserve_ok(
            args.remaining_seconds,
            p.deadline_reserve_seconds,
            next_attempt_cost,
        ) {
            return Ok(decision(
                class,
                ResilienceAction::FinalizeNow,
                false,
                true,
                "deadline_reserve",
            ));
        }

        let mut out = decision(class, retry_action, true, false, class.as_str());
        out.backoff_seconds = backoff;
        Ok(out)
    }
}

// --- the transport loop -----------------------------------------------------------

/// Whether the retry budget is consulted for this failure
/// (`budget_is_consultable`, `resilience.py:865`): a budget is there, a
/// retry could follow, the call is idempotent and the class retryable.
pub fn budget_is_consultable(
    has_budget: bool,
    is_last_attempt: bool,
    idempotent: bool,
    error_class: ResilienceErrorClass,
) -> bool {
    has_budget && !is_last_attempt && idempotent && RETRYABLE_ERROR_CLASSES.contains(&error_class)
}

/// What the loop does with a decision once the observer has seen it
/// (`resilience.py:916-962`).
#[derive(Clone, Debug, PartialEq)]
pub enum AfterDecision {
    /// Raise `ToolTransportRetryBudgetExhausted(message)` from the failure.
    GiveUp {
        /// The message of the exception raised.
        message: String,
    },
    /// Raise the failure again, unchanged (an abort, or a compress / shrink
    /// hand-off the transport does not own).
    Reraise,
    /// Issue the retry: rebuild first when asked, then sleep `backoff` when
    /// it is above zero.
    Retry {
        /// Whether the client is rebuilt before the retry.
        rebuild: bool,
        /// The seconds to sleep first.
        backoff: f64,
    },
}

/// [`AfterDecision`] of `decision`.
pub fn after_decision(decision: &ResilienceDecision) -> AfterDecision {
    if !decision.retryable {
        if decision.finalization_recommended {
            let message = if decision.reason_detail.is_empty() {
                FINALIZE_REASON.to_owned()
            } else {
                decision.reason_detail.clone()
            };
            return AfterDecision::GiveUp { message };
        }
        return AfterDecision::Reraise;
    }
    if matches!(
        decision.action,
        ResilienceAction::CompressAndRetry | ResilienceAction::ShrinkAndRetry
    ) {
        return AfterDecision::Reraise;
    }
    AfterDecision::Retry {
        rebuild: decision.action == ResilienceAction::RebuildAndRetry,
        backoff: decision.backoff_seconds,
    }
}

/// `max_attempts` as the loop takes it (`if max_attempts < 1: max_attempts = 1`).
pub fn effective_max_attempts(max_attempts: i64) -> i64 {
    max_attempts.max(1)
}

/// How a failure of `transport.invoke` is caught (`resilience.py:842-847`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureCatch {
    /// `ToolTransportRetryBudgetExhausted`, a cancellation, `GeneratorExit`,
    /// or no `Exception` at all: propagate unchanged.
    Propagate,
    /// An `Exception`: classify and decide.
    Handle,
}

/// What [`resilient_transport_call`] needs of its surroundings: the
/// transport, the optional budget, the clock, the observer, the sleep and
/// the randomness, each answering the way the reference's objects do.
pub trait TransportHost: Send {
    /// What a successful call returns.
    type Output: Send;
    /// What a failed call raises.
    type Failure: Send;

    /// `await transport.invoke(spec)`.
    fn invoke(&mut self) -> BoxFuture<'_, Result<Self::Output, Self::Failure>>;
    /// How the loop catches `failure`.
    fn catch(&self, failure: &Self::Failure) -> FailureCatch;
    /// `classify_transport_error(failure)`.
    fn classify(&mut self, failure: &Self::Failure) -> Result<ResilienceErrorClass, Self::Failure>;
    /// `transport_retry_after_seconds(failure)`.
    fn retry_after(&mut self, failure: &Self::Failure) -> Result<Option<f64>, Self::Failure>;
    /// `spec.idempotent`.
    fn idempotent(&self) -> bool;
    /// `spec.timeout_ms / 1000.0`.
    fn next_call_timeout_seconds(&self) -> f64;
    /// Whether a budget was passed.
    fn has_budget(&self) -> bool;
    /// `await budget.would_suppress(spec.host_key)`.
    fn would_suppress(&mut self) -> BoxFuture<'_, Result<bool, Self::Failure>>;
    /// `await budget.charge(spec.host_key)`.
    fn charge(&mut self) -> BoxFuture<'_, Result<(), Self::Failure>>;
    /// `await budget.deposit_success(spec.host_key)`.
    fn deposit_success(&mut self) -> BoxFuture<'_, Result<(), Self::Failure>>;
    /// `remaining_seconds_fn()`, or `None` when none is wired.
    fn remaining_seconds(&mut self) -> Result<Option<f64>, Self::Failure>;
    /// `policy.decide(...)`; `uniform` is the host's.
    fn decide(&mut self, args: &DecideArgs) -> Result<ResilienceDecision, Self::Failure>;
    /// `on_attempt(attempt, error_class, decision)`, its own failure caught
    /// and logged by the host (only a cancellation, `GeneratorExit` or a
    /// non-`Exception` comes back).
    fn on_attempt(
        &mut self,
        attempt: i64,
        error_class: ResilienceErrorClass,
        decision: &ResilienceDecision,
    ) -> Result<(), Self::Failure>;
    /// `await _maybe_rebuild_transport(transport)`: a missing hook is a
    /// no-op, a raising one is logged by the host; a cancellation comes back.
    fn rebuild(&mut self) -> BoxFuture<'_, Result<(), Self::Failure>>;
    /// `await sleep(seconds)`.
    fn sleep(&mut self, seconds: f64) -> BoxFuture<'_, Result<(), Self::Failure>>;
    /// `ToolTransportRetryBudgetExhausted(message, host_key=..., method_class=...)`
    /// raised from `cause`.
    fn give_up(&mut self, message: String, cause: Self::Failure) -> Self::Failure;
    /// `ToolTransportError("resilient_transport_call exhausted with no error")`.
    fn exhausted_with_no_error(&mut self) -> Self::Failure;
}

/// `resilient_transport_call` (`resilience.py:795`): drive `invoke` with
/// classify-then-act, charging the budget only for an issued retry, after
/// the rebuild and the backoff.
pub async fn resilient_transport_call<H: TransportHost>(
    host: &mut H,
    max_attempts: i64,
) -> Result<H::Output, H::Failure> {
    let max_attempts = effective_max_attempts(max_attempts);
    let mut previous_backoff = 0.0_f64;
    let mut last: Option<H::Failure> = None;

    let mut attempt = 1;
    while attempt <= max_attempts {
        let failure = match host.invoke().await {
            Ok(response) => {
                if host.has_budget() {
                    host.deposit_success().await?;
                }
                return Ok(response);
            }
            Err(failure) => failure,
        };
        if host.catch(&failure) == FailureCatch::Propagate {
            return Err(failure);
        }
        let error_class = host.classify(&failure)?;
        let is_last_attempt = attempt >= max_attempts;
        let consultable = budget_is_consultable(
            host.has_budget(),
            is_last_attempt,
            host.idempotent(),
            error_class,
        );
        let budget_suppressed = if consultable {
            host.would_suppress().await?
        } else {
            false
        };
        let remaining = host.remaining_seconds()?;
        let server_reset = host.retry_after(&failure)?;
        let decision = host.decide(&DecideArgs {
            error_class,
            idempotent: host.idempotent(),
            attempt,
            max_attempts,
            remaining_seconds: remaining,
            next_call_timeout_seconds: host.next_call_timeout_seconds(),
            previous_backoff_seconds: previous_backoff,
            server_reset_seconds: server_reset,
            budget_suppressed,
        })?;
        host.on_attempt(attempt, error_class, &decision)?;
        match after_decision(&decision) {
            AfterDecision::GiveUp { message } => return Err(host.give_up(message, failure)),
            AfterDecision::Reraise => return Err(failure),
            AfterDecision::Retry { rebuild, backoff } => {
                if rebuild {
                    host.rebuild().await?;
                }
                previous_backoff = backoff;
                if previous_backoff > 0.0 {
                    host.sleep(previous_backoff).await?;
                }
                if consultable {
                    host.charge().await?;
                }
            }
        }
        last = Some(failure);
        attempt += 1;
    }
    match last {
        Some(failure) => Err(failure),
        None => Err(host.exhausted_with_no_error()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never(_: f64, _: f64) -> Result<f64, ()> {
        panic!("no draw expected")
    }

    fn enabled(base: f64, max: f64, reserve: f64) -> ResiliencePolicy {
        ResiliencePolicy::new(PolicyParams {
            enabled: true,
            backoff_base_seconds: base,
            backoff_max_seconds: max,
            deadline_reserve_seconds: reserve,
        })
    }

    #[test]
    fn deterministic_abort_even_when_disabled() {
        let d = ResiliencePolicy::new(PolicyParams::DISABLED)
            .decide(
                &DecideArgs::new(ResilienceErrorClass::DeterministicAbort, true, 1, 3),
                &mut never,
            )
            .unwrap();
        assert_eq!(d.action, ResilienceAction::Abort);
        assert_eq!(d.reason_detail, "deterministic");
    }

    #[test]
    fn backoff_draws_from_first_window() {
        let mut seen = Vec::new();
        let mut draw = |lo: f64, hi: f64| -> Result<f64, ()> {
            seen.push((lo, hi));
            Ok(uniform_of(lo, hi, 0.5))
        };
        let d = decorrelated_jitter_backoff(1, 2.0, 3.0, 0.0, &mut draw).unwrap();
        assert_eq!(seen, vec![(2.0, 3.0)]);
        assert_eq!(d, 2.5);
    }

    #[test]
    fn honoured_reset_is_capped_and_wins() {
        let mut args = DecideArgs::new(ResilienceErrorClass::RateLimited, true, 1, 3);
        args.server_reset_seconds = Some(1.0e9);
        let d = enabled(1.0, 10.0, 0.0)
            .decide(&args, &mut |lo: f64, _hi: f64| Ok::<_, ()>(lo))
            .unwrap();
        assert_eq!(d.backoff_seconds, MAX_HONOURED_RATE_LIMIT_RESET_SECONDS);
        assert!(d.retryable);
    }

    #[test]
    fn reserve_refuses_expired_and_tight() {
        assert!(deadline_finalization_reserve_ok(None, 90.0, 27.0));
        assert!(!deadline_finalization_reserve_ok(Some(0.0), 0.0, 5.0));
        assert!(!deadline_finalization_reserve_ok(Some(115.0), 90.0, 27.0));
        assert!(deadline_finalization_reserve_ok(Some(118.0), 90.0, 27.0));
    }

    #[test]
    fn nan_reset_hint_passes_the_sign_check() {
        assert!(coerce_positive_seconds(Some(f64::NAN)).unwrap().is_nan());
        assert_eq!(coerce_positive_seconds(Some(0.0)), None);
        assert_eq!(coerce_positive_seconds(None), None);
    }

    #[test]
    fn after_decision_cases() {
        let mut d = decision(
            ResilienceErrorClass::Unknown,
            ResilienceAction::FinalizeNow,
            false,
            true,
            "",
        );
        assert_eq!(
            after_decision(&d),
            AfterDecision::GiveUp {
                message: FINALIZE_REASON.into()
            }
        );
        d.finalization_recommended = false;
        assert_eq!(after_decision(&d), AfterDecision::Reraise);
        let c = decision(
            ResilienceErrorClass::ContextOverflow,
            ResilienceAction::CompressAndRetry,
            true,
            false,
            "context_overflow",
        );
        assert_eq!(after_decision(&c), AfterDecision::Reraise);
    }
}
