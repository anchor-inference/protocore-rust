// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Universal resilience: classify, then act, over the provider and the tool
//! transport alike.
//!
//! The active counterpart to the resilience contracts: the classifier, the
//! backoff schedule, the deadline reserve, and the policy that turns a
//! classified failure into one decision.
//!
//! Everything here is backend-agnostic. No wire symbol, no provider name, no
//! status code appears — a backend attaches its own verdict to the failure and
//! this collapses that verdict onto a neutral class, or falls back on what the
//! message says.
//!
//! The stance that shapes the rest: an unrecognised structural failure is NOT
//! transient. Masking one as transient turns a bug into a retry storm and hides
//! it, so anything the classifier does not recognise aborts.

use crate::contracts::resilience::{
    RETRYABLE_ERROR_CLASSES, ResilienceAction, ResilienceDecision, ResilienceErrorClass,
};

// ---- neutral classification ----------------------------------------------
//
// Matched on the lower-cased message, so the classifier needs no wire-format
// symbol of any kind.

/// Signatures of a transport that took too long or is momentarily gone.
pub const TRANSIENT_TIMEOUT_MARKERS: [&str; 8] = [
    "deadline exceeded",
    "deadline_exceeded",
    "timed out",
    "timeout",
    "temporarily unavailable",
    "unavailable",
    "read timed out",
    "body read timed out",
];

/// Signatures of a socket that is already dead.
///
/// A reset, an abort or a broken pipe means the pooled connection is gone, so
/// the right move is to REBUILD the client before retrying rather than
/// re-issue on the same socket. The stdlib connection family is routed
/// structurally; these catch the rest.
pub const STALE_CONNECTION_MARKERS: [&str; 5] = [
    "connection reset",
    "connection aborted",
    "broken pipe",
    "econnreset",
    "epipe",
];

/// Signatures of a limit the caller has already reached.
pub const RATE_LIMIT_MARKERS: [&str; 7] = [
    "rate limit",
    "rate_limit",
    "too many requests",
    "resource_exhausted",
    "throttl",
    "retry in",
    "resets at",
];

/// A defensive ceiling on an HONOURED server-stated reset, in seconds.
///
/// A stated reset is honoured VERBATIM and deliberately NOT clipped to the
/// generic backoff ceiling — sleeping less than the stated window just
/// re-issues into a limit that is still closed, and the deadline reserve is
/// what decides retry against finalize. This is only a guard against a garbage
/// or hostile value pinning a sleep inside the loop: an order of magnitude
/// above any legitimate window and far above the finalization horizon, so it
/// can never shorten a real one.
pub const MAX_HONOURED_RATE_LIMIT_RESET_SECONDS: f64 = 3600.0;

/// The reasons a host's provider taxonomy uses, collapsed onto neutral classes.
///
/// Kept as text keys so the core never imports the host's enumeration: the
/// reason arrives as a string either way.
pub const LLM_REASON_TO_CLASS: [(&str, ResilienceErrorClass); 18] = [
    ("rate_limit", ResilienceErrorClass::RateLimited),
    ("long_context_tier", ResilienceErrorClass::ContextOverflow),
    ("overloaded", ResilienceErrorClass::TransientRetryable),
    ("server_error", ResilienceErrorClass::TransientRetryable),
    ("timeout", ResilienceErrorClass::TimeoutRebuild),
    ("context_overflow", ResilienceErrorClass::ContextOverflow),
    ("payload_too_large", ResilienceErrorClass::PayloadTooLarge),
    ("image_too_large", ResilienceErrorClass::PayloadTooLarge),
    ("auth", ResilienceErrorClass::DeterministicAbort),
    ("auth_permanent", ResilienceErrorClass::DeterministicAbort),
    ("billing", ResilienceErrorClass::DeterministicAbort),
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

/// Collapse a host classifier's reason onto a neutral class.
///
/// A reason nobody recognises is unknown rather than a guess: unknown is the
/// default-safe class, and guessing at a reason's meaning is how a permanent
/// failure ends up being retried.
pub fn reason_to_error_class(reason: &str) -> ResilienceErrorClass {
    LLM_REASON_TO_CLASS
        .iter()
        .find(|(name, _)| *name == reason)
        .map(|(_, class)| *class)
        .unwrap_or(ResilienceErrorClass::Unknown)
}

fn any_marker(haystack: &str, markers: &[&str]) -> bool {
    markers.iter().any(|marker| haystack.contains(marker))
}

/// True when the message says the socket is already gone.
pub fn has_stale_connection_marker(message: &str) -> bool {
    any_marker(message, &STALE_CONNECTION_MARKERS)
}

/// Classify from the message alone, or answer with nothing.
///
/// The order is the order of specificity: a limit is a limit whatever else the
/// message mentions; a dead socket needs a rebuild; a plain timeout does not.
/// Nothing recognised means the caller decides, and the caller's answer is to
/// abort.
pub fn classify_by_message(message: &str) -> Option<ResilienceErrorClass> {
    if any_marker(message, &RATE_LIMIT_MARKERS) {
        return Some(ResilienceErrorClass::RateLimited);
    }
    if any_marker(message, &STALE_CONNECTION_MARKERS) {
        return Some(ResilienceErrorClass::TimeoutRebuild);
    }
    if any_marker(message, &TRANSIENT_TIMEOUT_MARKERS) {
        return Some(ResilienceErrorClass::TransientRetryable);
    }
    None
}

/// A candidate reset or retry-after value, or nothing when it is unusable.
///
/// Nothing means "no usable hint", and every reason for that — absent,
/// non-numeric, zero or negative — reads the same to the caller.
pub fn positive_seconds(value: f64) -> Option<f64> {
    if value.is_nan() || value <= 0.0 {
        return None;
    }
    Some(value)
}

// ---- decorrelated-jitter backoff -----------------------------------------

/// The window the next backoff is drawn from, or nothing for no sleep at all.
///
/// Decorrelated jitter: the next sleep is drawn from `[base, previous * 3]`,
/// clipped to the ceiling. That gives exponential-ish growth without the
/// lockstep of a plain doubling, which is the whole point — every concurrent
/// retrier waking at the same instant is what turns a blip into a storm.
///
/// The FIRST retry has no previous sleep to decorrelate from, and seeding it
/// with zero collapses the window to the single point `base`: every retrier
/// then wakes at exactly `base`, which is precisely the lockstep the scheme
/// exists to break. It is seeded with `base` instead, so the first — and by
/// far the most common — retry draws from a real window.
///
/// Nothing is returned for a base of zero, which is an immediate re-issue and
/// keeps the loop a plain attempt-count loop, and for an attempt before the
/// first retry, which never sleeps.
pub fn backoff_window(
    attempt: i64,
    base_seconds: f64,
    max_seconds: f64,
    previous_delay: f64,
) -> Option<(f64, f64, f64)> {
    if attempt < 1 || base_seconds <= 0.0 {
        return None;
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
    let upper = base_seconds.max(effective_previous * 3.0).min(ceiling);
    let lower = base_seconds.min(upper);
    Some((lower, upper, ceiling))
}

/// Hold a drawn delay inside the window it was drawn for.
pub fn clamp_backoff(delay: f64, ceiling: f64) -> f64 {
    delay.min(ceiling).max(0.0)
}

// ---- deadline-aware finalization reserve ---------------------------------

/// Whether a retry still leaves the slice reserved for a full answer.
///
/// A deadline applies across all attempts, so a retry must never spend the
/// time its caller set aside to write the final answer. This only ever gives
/// up EARLIER; it can never widen a deadline.
///
/// The two ways of having no time left are deliberately different. An untracked
/// budget — nothing was ever stamped — leaves the gate inert. A tracked budget
/// that has EXPIRED refuses the retry: reading both as the same "no time" is
/// how a run ends up issuing more calls at the exact moment its budget ran out.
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
    (remaining - next_attempt_cost_seconds.max(0.0)) >= reserve_seconds.max(0.0)
}

// ---- classify-then-act policy --------------------------------------------

/// The action taken when a retry IS permitted — idempotent, within budget and
/// inside the reserve. What happens when it is not is decided separately.
/// What each class a retry is worth attempting for asks the caller to do
/// before attempting it. A class absent from here is not retried on its own
/// terms; asking anyway falls back to backing off.
pub const RETRY_ACTION_FOR_CLASS: [(ResilienceErrorClass, ResilienceAction); 6] = [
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

pub fn retry_action_for_class(error_class: ResilienceErrorClass) -> ResilienceAction {
    RETRY_ACTION_FOR_CLASS
        .iter()
        .find(|(class, _)| *class == error_class)
        .map(|(_, action)| *action)
        .unwrap_or(ResilienceAction::BackoffAndRetry)
}

/// The resolved knobs a policy decides with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PolicyParams {
    pub enabled: bool,
    pub backoff_base_seconds: f64,
    pub backoff_max_seconds: f64,
    pub deadline_reserve_seconds: f64,
}

impl Default for PolicyParams {
    /// What a policy built with no configuration decides with: nothing
    /// enabled, so every non-structural failure finalises on best evidence.
    fn default() -> Self {
        Self {
            enabled: false,
            backoff_base_seconds: 0.0,
            backoff_max_seconds: 0.0,
            deadline_reserve_seconds: 0.0,
        }
    }
}

fn decision(
    error_class: ResilienceErrorClass,
    action: ResilienceAction,
    reason_detail: &str,
) -> ResilienceDecision {
    ResilienceDecision {
        error_class,
        action,
        retryable: false,
        backoff_seconds: 0.0,
        finalization_recommended: false,
        reason_detail: reason_detail.to_string(),
    }
}

fn finalize(error_class: ResilienceErrorClass, reason_detail: &str) -> ResilienceDecision {
    ResilienceDecision {
        finalization_recommended: true,
        ..decision(error_class, ResilienceAction::FinalizeNow, reason_detail)
    }
}

/// What the policy has settled, or what it still needs to settle it.
#[derive(Clone, Debug, PartialEq)]
pub enum PolicyStep {
    /// Nothing else is needed; this is the verdict.
    Decided(ResilienceDecision),
    /// Every earlier gate passed. The caller draws the backoff for this
    /// attempt and comes back through [`decide_with_backoff`].
    NeedsBackoff {
        error_class: ResilienceErrorClass,
        retry_action: ResilienceAction,
    },
}

/// Every gate that can be answered before a backoff is drawn.
///
/// `attempt` is one-based and names the attempt that just failed.
pub fn decide_before_backoff(
    params: &PolicyParams,
    error_class: ResilienceErrorClass,
    idempotent: bool,
    attempt: i64,
    max_attempts: i64,
    budget_suppressed: bool,
) -> PolicyStep {
    // A deterministic no aborts even when resilience is switched off. A
    // structural failure has to surface unchanged; hiding it behind a
    // finalize turns a bug into a quiet degraded answer.
    if error_class == ResilienceErrorClass::DeterministicAbort {
        return PolicyStep::Decided(decision(
            error_class,
            ResilienceAction::Abort,
            "deterministic",
        ));
    }

    // The switch is honoured HERE and not only where the policy is built, so
    // the policy is safe as a primitive: a caller that builds one with
    // resilience off and asks for several attempts must not get a retry.
    if !params.enabled {
        return PolicyStep::Decided(finalize(error_class, "resilience_disabled"));
    }

    let retry_action = retry_action_for_class(error_class);

    // An overflowing context and an oversized payload are not transport
    // retries at all — the body has to change first. They are surfaced as
    // retryable so the caller compresses or shrinks and re-attempts; the
    // transport wrapper does not own compaction and will not blind-retry the
    // same body.
    if matches!(
        error_class,
        ResilienceErrorClass::ContextOverflow | ResilienceErrorClass::PayloadTooLarge
    ) {
        return PolicyStep::Decided(ResilienceDecision {
            retryable: true,
            ..decision(error_class, retry_action, error_class.as_str())
        });
    }

    if !RETRYABLE_ERROR_CLASSES.contains(&error_class) {
        return PolicyStep::Decided(decision(
            error_class,
            ResilienceAction::Abort,
            error_class.as_str(),
        ));
    }

    // Classify, do not retry, mutations. A non-idempotent call is never
    // blind-retried: the runtime tells the model what the commit state is by
    // reading it back, rather than issuing the write again and hoping.
    if !idempotent {
        return PolicyStep::Decided(finalize(error_class, "non_idempotent_no_retry"));
    }

    if attempt >= max_attempts {
        return PolicyStep::Decided(finalize(error_class, "attempts_exhausted"));
    }

    // The bucket is empty: the host is failing enough that re-issuing only
    // feeds the storm. Give up on best evidence.
    if budget_suppressed {
        return PolicyStep::Decided(finalize(error_class, "retry_budget_exhausted"));
    }

    PolicyStep::NeedsBackoff {
        error_class,
        retry_action,
    }
}

/// Finish the decision once the backoff for this attempt is known.
///
/// The backoff is computed BEFORE the reserve is checked on purpose: what the
/// next attempt costs is its sleep PLUS the call it would then make, and
/// gating on the previous sleep — zero on the first retry — lets a retry eat
/// the finalization slice.
pub fn decide_with_backoff(
    params: &PolicyParams,
    error_class: ResilienceErrorClass,
    retry_action: ResilienceAction,
    backoff: f64,
    server_reset_seconds: Option<f64>,
    remaining_seconds: Option<f64>,
    next_call_timeout_seconds: f64,
) -> ResilienceDecision {
    let mut backoff = backoff;
    // Honour a stated reset. When the host said when the window reopens,
    // a shorter generic backoff just re-issues into the same closed limit, so
    // the stated reset wins and is taken verbatim — not clipped to the generic
    // ceiling. Only for a rate limit: a reset window is a rate-limit
    // affordance, not a universal override of every class's schedule.
    if error_class == ResilienceErrorClass::RateLimited
        && let Some(reset) = server_reset_seconds
        && reset > 0.0
    {
        backoff = backoff.max(reset.min(MAX_HONOURED_RATE_LIMIT_RESET_SECONDS));
    }

    let next_attempt_cost_seconds = backoff + next_call_timeout_seconds.max(0.0);
    if !deadline_finalization_reserve_ok(
        remaining_seconds,
        params.deadline_reserve_seconds,
        next_attempt_cost_seconds,
    ) {
        return finalize(error_class, "deadline_reserve");
    }

    ResilienceDecision {
        retryable: true,
        backoff_seconds: backoff,
        ..decision(error_class, retry_action, error_class.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> PolicyParams {
        PolicyParams {
            enabled: true,
            backoff_base_seconds: 0.0,
            backoff_max_seconds: 0.0,
            deadline_reserve_seconds: 0.0,
        }
    }

    #[test]
    fn a_reason_nobody_recognises_is_unknown_rather_than_a_guess() {
        assert_eq!(
            reason_to_error_class("rate_limit"),
            ResilienceErrorClass::RateLimited
        );
        assert_eq!(
            reason_to_error_class("timeout"),
            ResilienceErrorClass::TimeoutRebuild
        );
        assert_eq!(
            reason_to_error_class("billing"),
            ResilienceErrorClass::DeterministicAbort
        );
        assert_eq!(
            reason_to_error_class("something new"),
            ResilienceErrorClass::Unknown
        );
    }

    #[test]
    fn the_message_is_read_from_the_most_specific_signature_down() {
        assert_eq!(
            classify_by_message("429 rate limit, resets at 12:00"),
            Some(ResilienceErrorClass::RateLimited)
        );
        assert_eq!(
            classify_by_message("connection reset by peer"),
            Some(ResilienceErrorClass::TimeoutRebuild)
        );
        assert_eq!(
            classify_by_message("read timed out"),
            Some(ResilienceErrorClass::TransientRetryable)
        );
        assert_eq!(classify_by_message("segmentation fault"), None);
        // A limit that also mentions a timeout is still a limit.
        assert_eq!(
            classify_by_message("too many requests; timed out waiting"),
            Some(ResilienceErrorClass::RateLimited)
        );
        assert!(has_stale_connection_marker("epipe"));
        assert!(!has_stale_connection_marker("timed out"));
    }

    #[test]
    fn only_a_positive_number_is_a_usable_hint() {
        assert_eq!(positive_seconds(1.5), Some(1.5));
        assert_eq!(positive_seconds(0.0), None);
        assert_eq!(positive_seconds(-1.0), None);
        assert_eq!(positive_seconds(f64::NAN), None);
    }

    #[test]
    fn nothing_sleeps_before_the_first_retry_or_with_no_base() {
        assert_eq!(backoff_window(0, 1.0, 10.0, 0.0), None);
        assert_eq!(backoff_window(3, 0.0, 10.0, 0.0), None);
        assert_eq!(backoff_window(-1, 1.0, 10.0, 5.0), None);
    }

    #[test]
    fn the_first_retry_draws_from_a_window_and_not_a_point() {
        let (lower, upper, ceiling) = backoff_window(1, 1.0, 10.0, 0.0).expect("window");
        assert_eq!(lower, 1.0);
        assert_eq!(upper, 3.0);
        assert_eq!(ceiling, 10.0);
    }

    #[test]
    fn the_ceiling_clips_the_window_and_the_draw() {
        let (lower, upper, ceiling) = backoff_window(1, 2.0, 3.0, 0.0).expect("window");
        assert_eq!((lower, upper, ceiling), (2.0, 3.0, 3.0));
        let (lower, upper, ceiling) = backoff_window(5, 1.0, 4.0, 100.0).expect("window");
        assert_eq!((lower, upper, ceiling), (1.0, 4.0, 4.0));
        assert_eq!(clamp_backoff(99.0, 4.0), 4.0);
        assert_eq!(clamp_backoff(-1.0, 4.0), 0.0);
        // With no ceiling configured the base is the ceiling.
        let (_, upper, ceiling) = backoff_window(2, 2.0, 0.0, 5.0).expect("window");
        assert_eq!((upper, ceiling), (2.0, 2.0));
    }

    #[test]
    fn an_untracked_budget_is_inert_and_an_expired_one_refuses() {
        assert!(deadline_finalization_reserve_ok(None, 90.0, 27.0));
        assert!(!deadline_finalization_reserve_ok(Some(0.0), 90.0, 27.0));
        assert!(!deadline_finalization_reserve_ok(Some(-3.0), 0.0, 0.0));
        assert!(deadline_finalization_reserve_ok(Some(120.0), 90.0, 27.0));
        assert!(!deadline_finalization_reserve_ok(Some(100.0), 90.0, 27.0));
        assert!(deadline_finalization_reserve_ok(Some(100.0), 90.0, -5.0));
    }

    #[test]
    fn a_structural_failure_aborts_even_with_resilience_switched_off() {
        for params in [PolicyParams::default(), on()] {
            let step = decide_before_backoff(
                &params,
                ResilienceErrorClass::DeterministicAbort,
                true,
                1,
                5,
                false,
            );
            let PolicyStep::Decided(verdict) = step else {
                panic!("expected a verdict");
            };
            assert_eq!(verdict.action, ResilienceAction::Abort);
            assert!(!verdict.retryable);
            assert!(!verdict.finalization_recommended);
            assert_eq!(verdict.reason_detail, "deterministic");
        }
    }

    #[test]
    fn a_policy_that_is_switched_off_finalises_rather_than_retries() {
        let step = decide_before_backoff(
            &PolicyParams::default(),
            ResilienceErrorClass::TransientRetryable,
            true,
            1,
            5,
            false,
        );
        let PolicyStep::Decided(verdict) = step else {
            panic!("expected a verdict");
        };
        assert_eq!(verdict.action, ResilienceAction::FinalizeNow);
        assert!(verdict.finalization_recommended);
        assert_eq!(verdict.reason_detail, "resilience_disabled");
    }

    #[test]
    fn a_body_that_has_to_change_is_handed_back_to_change_it() {
        for (class, action) in [
            (
                ResilienceErrorClass::ContextOverflow,
                ResilienceAction::CompressAndRetry,
            ),
            (
                ResilienceErrorClass::PayloadTooLarge,
                ResilienceAction::ShrinkAndRetry,
            ),
        ] {
            let PolicyStep::Decided(verdict) =
                decide_before_backoff(&on(), class, true, 1, 5, false)
            else {
                panic!("expected a verdict");
            };
            assert_eq!(verdict.action, action);
            assert!(verdict.retryable);
            assert_eq!(verdict.backoff_seconds, 0.0);
        }
    }

    #[test]
    fn a_mutation_is_never_blind_retried() {
        let PolicyStep::Decided(verdict) = decide_before_backoff(
            &on(),
            ResilienceErrorClass::TransientRetryable,
            false,
            1,
            5,
            false,
        ) else {
            panic!("expected a verdict");
        };
        assert_eq!(verdict.action, ResilienceAction::FinalizeNow);
        assert_eq!(verdict.reason_detail, "non_idempotent_no_retry");
    }

    #[test]
    fn the_attempt_count_and_the_budget_each_end_the_retries() {
        let exhausted = decide_before_backoff(
            &on(),
            ResilienceErrorClass::TransientRetryable,
            true,
            3,
            3,
            false,
        );
        let PolicyStep::Decided(verdict) = exhausted else {
            panic!("expected a verdict");
        };
        assert_eq!(verdict.reason_detail, "attempts_exhausted");

        let suppressed = decide_before_backoff(
            &on(),
            ResilienceErrorClass::TransientRetryable,
            true,
            1,
            3,
            true,
        );
        let PolicyStep::Decided(verdict) = suppressed else {
            panic!("expected a verdict");
        };
        assert_eq!(verdict.reason_detail, "retry_budget_exhausted");
    }

    #[test]
    fn a_retryable_class_asks_for_its_backoff() {
        let step = decide_before_backoff(
            &on(),
            ResilienceErrorClass::TimeoutRebuild,
            true,
            1,
            3,
            false,
        );
        assert_eq!(
            step,
            PolicyStep::NeedsBackoff {
                error_class: ResilienceErrorClass::TimeoutRebuild,
                retry_action: ResilienceAction::RebuildAndRetry,
            }
        );
    }

    #[test]
    fn a_stated_reset_wins_and_is_taken_verbatim() {
        let params = PolicyParams {
            enabled: true,
            backoff_base_seconds: 1.0,
            backoff_max_seconds: 4.0,
            deadline_reserve_seconds: 0.0,
        };
        let verdict = decide_with_backoff(
            &params,
            ResilienceErrorClass::RateLimited,
            ResilienceAction::BackoffAndRetry,
            2.0,
            Some(120.0),
            None,
            0.0,
        );
        // Well past the generic ceiling of four seconds, on purpose.
        assert_eq!(verdict.backoff_seconds, 120.0);
        assert!(verdict.retryable);

        // A hostile value is still capped.
        let absurd = decide_with_backoff(
            &params,
            ResilienceErrorClass::RateLimited,
            ResilienceAction::BackoffAndRetry,
            2.0,
            Some(999_999.0),
            None,
            0.0,
        );
        assert_eq!(
            absurd.backoff_seconds,
            MAX_HONOURED_RATE_LIMIT_RESET_SECONDS
        );

        // And it is only honoured for a rate limit.
        let other = decide_with_backoff(
            &params,
            ResilienceErrorClass::TransientRetryable,
            ResilienceAction::BackoffAndRetry,
            2.0,
            Some(120.0),
            None,
            0.0,
        );
        assert_eq!(other.backoff_seconds, 2.0);
    }

    #[test]
    fn the_reserve_counts_the_next_call_and_not_the_last_sleep() {
        let params = PolicyParams {
            enabled: true,
            backoff_base_seconds: 0.0,
            backoff_max_seconds: 0.0,
            deadline_reserve_seconds: 90.0,
        };
        let refused = decide_with_backoff(
            &params,
            ResilienceErrorClass::TransientRetryable,
            ResilienceAction::BackoffAndRetry,
            0.0,
            None,
            Some(100.0),
            30.0,
        );
        assert_eq!(refused.action, ResilienceAction::FinalizeNow);
        assert_eq!(refused.reason_detail, "deadline_reserve");

        let allowed = decide_with_backoff(
            &params,
            ResilienceErrorClass::TransientRetryable,
            ResilienceAction::BackoffAndRetry,
            0.0,
            None,
            Some(200.0),
            30.0,
        );
        assert!(allowed.retryable);
        assert_eq!(allowed.reason_detail, "transient_retryable");
    }
}
