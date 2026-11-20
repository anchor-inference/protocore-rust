// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/recovery.py @ 0e80b0c: one recovery
//! allowance for a run, and when a host may re-drive it.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::llm::ProviderFailureReason;
use crate::contracts::outcome::{RunCause, RunOutcome};
use crate::contracts::types::str_enum;

str_enum!(
    /// Which layer drew from the budget.
    RecoveryKind {
        /// The same provider tried again: a rate limit, a timeout, a stalled stream, a server
        /// error.
        TransientRetry = "transient_retry",
        /// The next rung of the provider chain.
        ChainAdvance = "chain_advance",
        /// A re-ask after a round that came back with nothing usable in it.
        EmptyResponse = "empty_response",
        /// A request shrunk (its output cap lowered, or the history compacted) after the context
        /// window refused it.
        ContextOverflow = "context_overflow",
        /// A host re-driving a run that failed on an outage, as a new run.
        Redrive = "redrive",
        /// A host re-driving a run that failed on an overflow, after compacting.
        OverflowRedrive = "overflow_redrive",
    }
);

/// Provider failures that are an outage, not a fault of the request.
pub const OUTAGE_FAILURE_REASONS: &[ProviderFailureReason] = &[
    ProviderFailureReason::RateLimit,
    ProviderFailureReason::Overloaded,
    ProviderFailureReason::ServerError,
    ProviderFailureReason::Timeout,
    ProviderFailureReason::Connection,
];

/// Cause kinds that are an outage when no provider verdict says more.
const OUTAGE_KINDS: &[&str] = &["llm_rate_limit", "llm_timeout", "llm_stream_idle"];
/// The cause kind of a context overflow.
const OVERFLOW_KIND: &str = "llm_context_window_exceeded";
/// The base of the redrive backoff's exponent.
const BACKOFF_GROWTH: f64 = 2.0;

/// Seconds since the unix epoch now (`time.time()`).
pub fn wall_clock_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn now_or(now: Option<f64>) -> f64 {
    now.unwrap_or_else(wall_clock_seconds)
}

/// Attempts and wall clock spent recovering since the provider last answered.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct RecoveryBudget {
    /// How many draws a stretch may make; `None` counts without a bound.
    pub max_attempts: Option<i64>,
    /// How long a stretch may last from its first draw; `None` is no bound.
    pub max_seconds: Option<f64>,
    /// Draws made in this stretch.
    pub attempts: i64,
    /// The same draws by :class:`RecoveryKind` value.
    pub by_kind: IndexMap<String, i64>,
    /// The epoch second of the stretch's first draw, or `None` before it.
    pub started_at: Option<f64>,
}

impl RecoveryBudget {
    /// A budget of `max_attempts` attempts and `max_seconds` seconds; `None` is no bound.
    pub fn new(max_attempts: Option<i64>, max_seconds: Option<f64>) -> Self {
        Self {
            max_attempts,
            max_seconds,
            ..Self::default()
        }
    }

    /// Draws left in this stretch, `None` when attempts are unbounded.
    pub fn remaining_attempts(&self) -> Option<i64> {
        self.max_attempts.map(|max| (max - self.attempts).max(0))
    }

    /// Seconds since the stretch's first draw; 0 before it.
    pub fn elapsed(&self, now: Option<f64>) -> f64 {
        match self.started_at {
            None => 0.0,
            Some(started) => (now_or(now) - started).max(0.0),
        }
    }

    /// Whether one more draw, made `wait_seconds` from `now`, is within the bounds.
    pub fn permits(&self, now: Option<f64>, wait_seconds: f64) -> bool {
        if self.max_attempts.is_some_and(|max| self.attempts >= max) {
            return false;
        }
        if let (Some(max), Some(_)) = (self.max_seconds, self.started_at) {
            return self.elapsed(now) + wait_seconds <= max;
        }
        true
    }

    /// Spend one attempt on `kind`; `false`, with nothing spent, when the bounds refuse.
    pub fn draw(&mut self, kind: &str, now: Option<f64>) -> bool {
        let moment = now_or(now);
        if !self.permits(Some(moment), 0.0) {
            return false;
        }
        if self.started_at.is_none() {
            self.started_at = Some(moment);
        }
        self.attempts += 1;
        *self.by_kind.entry(kind.to_owned()).or_insert(0) += 1;
        true
    }

    /// Draws made on `kind` in this stretch.
    pub fn spent_on(&self, kind: &str) -> i64 {
        self.by_kind.get(kind).copied().unwrap_or(0)
    }

    /// End the stretch: the provider answered, so the allowance starts over.
    pub fn settle(&mut self) {
        self.attempts = 0;
        self.by_kind.clear();
        self.started_at = None;
    }

    /// The JSON form a snapshot carries.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert(
            "max_attempts".into(),
            self.max_attempts.map_or(Value::Null, Value::from),
        );
        out.insert(
            "max_seconds".into(),
            self.max_seconds.map_or(Value::Null, Value::from),
        );
        out.insert("attempts".into(), Value::from(self.attempts));
        out.insert(
            "by_kind".into(),
            Value::Object(
                self.by_kind
                    .iter()
                    .map(|(key, count)| (key.clone(), Value::from(*count)))
                    .collect(),
            ),
        );
        out.insert(
            "started_at".into(),
            self.started_at.map_or(Value::Null, Value::from),
        );
        out
    }

    /// Read [`RecoveryBudget::to_dict`] back; `None` for a payload that is not an object.
    pub fn from_dict(raw: &Value) -> Option<Self> {
        let raw = raw.as_object()?;
        let by_kind = match raw.get("by_kind") {
            Some(Value::Object(map)) => map
                .iter()
                .filter_map(|(key, value)| count_of(Some(value)).map(|count| (key.clone(), count)))
                .collect(),
            _ => IndexMap::new(),
        };
        Some(Self {
            max_attempts: count_of(raw.get("max_attempts")),
            max_seconds: seconds_of(raw.get("max_seconds")),
            attempts: count_of(raw.get("attempts")).unwrap_or(0),
            by_kind,
            started_at: seconds_of(raw.get("started_at")),
        })
    }
}

/// A real non-negative integer (not a bool, not a float).
pub fn count_of(value: Option<&Value>) -> Option<i64> {
    value?.as_i64().filter(|count| *count >= 0)
}

/// A non-negative number of seconds (an int or a float, not a bool).
fn seconds_of(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64().filter(|seconds| *seconds >= 0.0),
        _ => None,
    }
}

/// The bounds and backoff a run's constants state for recovery.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecoveryBounds {
    /// At most this many recovery attempts; `None` is no bound.
    pub budget_max_attempts: Option<i64>,
    /// At most this many seconds of recovery; `None` is no bound.
    pub budget_max_seconds: Option<f64>,
    /// At most this many re-drives of an overflowed request.
    pub overflow_redrive_max_attempts: i64,
    /// The first re-drive's backoff, in seconds; each next one doubles.
    pub redrive_backoff_base_seconds: f64,
    /// The longest backoff of a re-drive, in seconds.
    pub redrive_backoff_max_seconds: f64,
}

/// A fresh budget with the bounds the constants state (`mint_recovery_budget`);
/// a negative bound is no bound.
pub fn mint_recovery_budget(bounds: &RecoveryBounds) -> RecoveryBudget {
    RecoveryBudget::new(
        bounds.budget_max_attempts.filter(|count| *count >= 0),
        bounds.budget_max_seconds.filter(|seconds| *seconds >= 0.0),
    )
}

/// Seconds a host should wait before re-driving a failed run, or `None` not to.
pub fn recoverable_after(
    outcome: RunOutcome,
    cause: Option<&RunCause>,
    budget: &RecoveryBudget,
    bounds: &RecoveryBounds,
    now: Option<f64>,
) -> Option<f64> {
    if outcome != RunOutcome::Failed {
        return None;
    }
    let cause = cause?;
    let failure = cause.failure.as_ref();
    let reason = failure.map(|failure| failure.reason);
    if cause.kind == OVERFLOW_KIND || reason == Some(ProviderFailureReason::ContextOverflow) {
        if budget.spent_on(RecoveryKind::OverflowRedrive.as_str())
            >= bounds.overflow_redrive_max_attempts
        {
            return None;
        }
        return budget.permits(now, 0.0).then_some(0.0);
    }
    let outage = match failure {
        Some(failure) => {
            failure.retryable
                && OUTAGE_FAILURE_REASONS.contains(&failure.reason)
                && !failure.reason.is_permanent()
        }
        None => OUTAGE_KINDS.contains(&cause.kind.as_str()),
    };
    if !outage {
        return None;
    }
    let exponent = budget.spent_on(RecoveryKind::Redrive.as_str());
    let growth = BACKOFF_GROWTH.powi(i32::try_from(exponent).unwrap_or(i32::MAX));
    let mut delay =
        (bounds.redrive_backoff_base_seconds * growth).min(bounds.redrive_backoff_max_seconds);
    if let Some(after) = failure.and_then(|failure| failure.retry_after_seconds) {
        delay = delay.max(after);
    }
    budget.permits(now, delay).then_some(delay)
}
