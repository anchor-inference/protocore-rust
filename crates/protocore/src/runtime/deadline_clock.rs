// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Restore one deadline budget across a snapshot resume.
//!
//! Wall-clock epoch alone cannot preserve consumed time: a persisted epoch
//! ahead of the recovering node (a backward clock correction, a VM restore,
//! cross-node skew) makes `max(0, now - epoch)` restart elapsed at zero on
//! every re-drive. A monotonic-independent consumed duration is kept next to
//! the epoch and the anchor is taken from the larger of that duration and the
//! observed wall elapsed.

use serde_json::Value;

/// The persisted deadline clock is not a finite nonnegative number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDeadlineSnapshot(pub String);

impl std::fmt::Display for InvalidDeadlineSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidDeadlineSnapshot {}

/// A validated epoch and the monotonic anchor that preserves consumed time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeadlineClockRestore {
    pub epoch: f64,
    pub monotonic_anchor: f64,
    pub elapsed_seconds: f64,
}

/// What a persisted field may hold before it is parsed.
///
/// The reference refuses a `bool` explicitly, so the distinction between a
/// boolean and a number has to survive as far as the parse.
#[derive(Debug, Clone, PartialEq)]
pub enum DeadlineField {
    Number(f64),
    Bool(bool),
    Other,
}

impl DeadlineField {
    /// Read one field off a persisted snapshot value.
    pub fn from_value(value: Option<&Value>) -> Self {
        match value {
            None => Self::Number(0.0),
            Some(Value::Bool(b)) => Self::Bool(*b),
            Some(Value::Number(n)) => match n.as_f64() {
                Some(f) => Self::Number(f),
                None => Self::Other,
            },
            Some(_) => Self::Other,
        }
    }
}

/// Return a finite nonnegative duration or epoch, or refuse before any restore.
pub fn parse_deadline_seconds(
    value: &DeadlineField,
    field_name: &str,
) -> Result<f64, InvalidDeadlineSnapshot> {
    let refuse = || {
        InvalidDeadlineSnapshot(format!(
            "{field_name} must be a finite nonnegative number"
        ))
    };
    let parsed = match value {
        DeadlineField::Number(f) => *f,
        DeadlineField::Bool(_) | DeadlineField::Other => return Err(refuse()),
    };
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(refuse());
    }
    Ok(parsed)
}

/// Seconds already charged to the budget, or `0.0` when the clock is unstamped.
pub fn consumed_deadline_seconds(started_monotonic: f64, now_monotonic: f64) -> f64 {
    if started_monotonic == 0.0 {
        return 0.0;
    }
    let elapsed = now_monotonic - started_monotonic;
    if elapsed < 0.0 {
        return 0.0;
    }
    elapsed
}

/// Validate the snapshot fields and re-anchor without restarting elapsed.
///
/// A future-relative epoch contributes no wall elapsed. Already-consumed time
/// still binds the next resume, so a second re-drive cannot reset the budget.
/// Exact `0.0` remains the unstamped sentinel for both fields.
pub fn restore_deadline_clock(
    persisted_epoch: &DeadlineField,
    persisted_elapsed: &DeadlineField,
    now_wall: f64,
    now_monotonic: f64,
) -> Result<DeadlineClockRestore, InvalidDeadlineSnapshot> {
    let epoch = parse_deadline_seconds(persisted_epoch, "run_started_epoch")?;
    let stored_elapsed =
        parse_deadline_seconds(persisted_elapsed, "run_deadline_elapsed_seconds")?;
    let mut wall_elapsed = 0.0;
    if epoch > 0.0 && now_wall >= epoch {
        wall_elapsed = now_wall - epoch;
    }
    let elapsed = if stored_elapsed > wall_elapsed {
        stored_elapsed
    } else {
        wall_elapsed
    };
    if epoch == 0.0 && elapsed == 0.0 {
        return Ok(DeadlineClockRestore {
            epoch: 0.0,
            monotonic_anchor: 0.0,
            elapsed_seconds: 0.0,
        });
    }
    Ok(DeadlineClockRestore {
        epoch,
        monotonic_anchor: now_monotonic - elapsed,
        elapsed_seconds: elapsed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(v: f64) -> DeadlineField {
        DeadlineField::Number(v)
    }

    #[test]
    fn an_unstamped_clock_charges_nothing() {
        assert_eq!(consumed_deadline_seconds(0.0, 500.0), 0.0);
        assert_eq!(consumed_deadline_seconds(100.0, 90.0), 0.0);
        assert_eq!(consumed_deadline_seconds(100.0, 130.0), 30.0);
    }

    #[test]
    fn a_boolean_is_refused_where_a_number_is_required() {
        assert!(
            parse_deadline_seconds(&DeadlineField::Bool(true), "run_started_epoch").is_err()
        );
        assert!(parse_deadline_seconds(&num(f64::INFINITY), "x").is_err());
        assert!(parse_deadline_seconds(&num(-1.0), "x").is_err());
        assert_eq!(parse_deadline_seconds(&num(2.5), "x"), Ok(2.5));
    }

    #[test]
    fn a_future_epoch_does_not_restart_the_consumed_budget() {
        let restored =
            restore_deadline_clock(&num(2_000.0), &num(40.0), 1_000.0, 500.0).expect("restore");
        assert_eq!(restored.elapsed_seconds, 40.0);
        assert_eq!(restored.monotonic_anchor, 460.0);
        assert_eq!(restored.epoch, 2_000.0);
    }

    #[test]
    fn wall_elapsed_wins_when_it_exceeds_the_persisted_duration() {
        let restored =
            restore_deadline_clock(&num(1_000.0), &num(5.0), 1_100.0, 500.0).expect("restore");
        assert_eq!(restored.elapsed_seconds, 100.0);
        assert_eq!(restored.monotonic_anchor, 400.0);
    }

    #[test]
    fn both_fields_at_zero_stay_the_unstamped_sentinel() {
        let restored =
            restore_deadline_clock(&num(0.0), &num(0.0), 1_100.0, 500.0).expect("restore");
        assert_eq!(restored.epoch, 0.0);
        assert_eq!(restored.monotonic_anchor, 0.0);
        assert_eq!(restored.elapsed_seconds, 0.0);
    }
}
