// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/deadline_clock.py @ 5e0f073.
//!
//! Restore one deadline budget across snapshot resume.
//!
//! Wall-clock epoch alone cannot preserve consumed time: a persisted epoch
//! ahead of the recovering node (backward clock correction, VM restore,
//! cross-node skew) makes `max(0, now - epoch)` restart elapsed at zero on
//! every re-drive. This module keeps a monotonic-independent consumed
//! duration next to the epoch and re-anchors from the larger of that duration
//! and observed wall elapsed.

use serde_json::Value;

/// Persisted deadline clock is not a finite nonnegative number
/// (`InvalidDeadlineSnapshot`, a `ValueError`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct InvalidDeadlineSnapshot(pub String);

/// Validated epoch and the monotonic anchor that preserves consumed time.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct DeadlineClockRestore {
    /// The epoch the deadline is measured from.
    pub epoch: f64,
    /// The monotonic clock's reading that stands for the epoch.
    pub monotonic_anchor: f64,
    /// The seconds already consumed.
    pub elapsed_seconds: f64,
}

/// A persisted number as the reference's `object` parameter can be: a `bool`
/// and anything that is not an `int` or a `float` are refused.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum DeadlineValue {
    /// A `bool`, which is refused.
    Bool(bool),
    /// An `int`.
    Int(i64),
    /// A `float`.
    Float(f64),
    /// Anything else (`None`, a string, a container).
    Other,
}

impl DeadlineValue {
    /// The persisted JSON value as the reference reads it back.
    pub fn from_json(value: &Value) -> Self {
        match value {
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Number(number) => match number.as_i64() {
                Some(int) => Self::Int(int),
                None => Self::Float(number.as_f64().unwrap_or(f64::NAN)),
            },
            _ => Self::Other,
        }
    }
}

impl Default for DeadlineValue {
    /// The parameter default, `0.0`.
    fn default() -> Self {
        Self::Float(0.0)
    }
}

/// Return a finite nonnegative duration/epoch, or raise before any restore.
pub fn parse_deadline_seconds(
    value: DeadlineValue,
    field_name: &str,
) -> Result<f64, InvalidDeadlineSnapshot> {
    let parsed = match value {
        DeadlineValue::Bool(_) | DeadlineValue::Other => None,
        DeadlineValue::Int(int) => Some(int as f64),
        DeadlineValue::Float(float) => Some(float),
    };
    match parsed {
        Some(parsed) if parsed.is_finite() && parsed >= 0.0 => Ok(parsed),
        _ => Err(InvalidDeadlineSnapshot(format!(
            "{field_name} must be a finite nonnegative number"
        ))),
    }
}

/// Seconds already charged to the budget, or 0.0 when the clock is unstamped.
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

/// Validate snapshot fields and re-anchor without restarting elapsed.
///
/// A future-relative epoch contributes no wall elapsed. Already-consumed time
/// still binds the next resume so a second re-drive cannot reset the budget.
/// Exact `0.0` remains the unstamped sentinel for both fields.
pub fn restore_deadline_clock(
    persisted_epoch: DeadlineValue,
    persisted_elapsed: DeadlineValue,
    now_wall: f64,
    now_monotonic: f64,
) -> Result<DeadlineClockRestore, InvalidDeadlineSnapshot> {
    let epoch = parse_deadline_seconds(persisted_epoch, "run_started_epoch")?;
    let stored_elapsed = parse_deadline_seconds(persisted_elapsed, "run_deadline_elapsed_seconds")?;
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
    use serde_json::json;

    fn restore(epoch: Value, elapsed: Value, wall: f64, mono: f64) -> DeadlineClockRestore {
        restore_deadline_clock(
            DeadlineValue::from_json(&epoch),
            DeadlineValue::from_json(&elapsed),
            wall,
            mono,
        )
        .unwrap()
    }

    #[test]
    fn a_bool_or_a_non_number_is_refused_with_the_field_named() {
        for bad in [
            json!(true),
            json!(false),
            json!(null),
            json!("5"),
            json!([1]),
        ] {
            let error = parse_deadline_seconds(DeadlineValue::from_json(&bad), "f").unwrap_err();
            assert_eq!(error.to_string(), "f must be a finite nonnegative number");
        }
    }

    #[test]
    fn a_negative_or_non_finite_number_is_refused() {
        for bad in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(parse_deadline_seconds(DeadlineValue::Float(bad), "f").is_err());
        }
        assert!(parse_deadline_seconds(DeadlineValue::Int(-1), "f").is_err());
    }

    #[test]
    fn an_int_and_a_float_are_accepted_as_floats() {
        assert_eq!(parse_deadline_seconds(DeadlineValue::Int(7), "f"), Ok(7.0));
        assert_eq!(
            parse_deadline_seconds(DeadlineValue::Float(0.0), "f"),
            Ok(0.0)
        );
    }

    #[test]
    fn the_default_is_the_unstamped_zero() {
        assert_eq!(DeadlineValue::default(), DeadlineValue::Float(0.0));
    }

    #[test]
    fn consumed_is_zero_for_an_unstamped_clock() {
        assert_eq!(consumed_deadline_seconds(0.0, 99.0), 0.0);
    }

    #[test]
    fn consumed_is_zero_when_the_monotonic_clock_went_back() {
        assert_eq!(consumed_deadline_seconds(10.0, 4.0), 0.0);
    }

    #[test]
    fn consumed_is_the_difference() {
        assert_eq!(consumed_deadline_seconds(10.0, 14.5), 4.5);
        assert_eq!(consumed_deadline_seconds(10.0, 10.0), 0.0);
    }

    #[test]
    fn two_unstamped_fields_restore_the_unstamped_clock() {
        let got = restore(json!(0.0), json!(0.0), 1000.0, 50.0);
        assert_eq!(
            got,
            DeadlineClockRestore {
                epoch: 0.0,
                monotonic_anchor: 0.0,
                elapsed_seconds: 0.0
            }
        );
    }

    #[test]
    fn wall_elapsed_wins_over_a_smaller_stored_elapsed() {
        let got = restore(json!(900.0), json!(30.0), 1000.0, 50.0);
        assert_eq!(got.elapsed_seconds, 100.0);
        assert_eq!(got.monotonic_anchor, -50.0);
        assert_eq!(got.epoch, 900.0);
    }

    #[test]
    fn stored_elapsed_wins_when_the_epoch_is_in_the_future() {
        let got = restore(json!(2000.0), json!(40.0), 1000.0, 50.0);
        assert_eq!(got.elapsed_seconds, 40.0);
        assert_eq!(got.monotonic_anchor, 10.0);
        assert_eq!(got.epoch, 2000.0);
    }

    #[test]
    fn an_equal_epoch_counts_zero_wall_elapsed() {
        let got = restore(json!(1000.0), json!(0.0), 1000.0, 50.0);
        assert_eq!(got.elapsed_seconds, 0.0);
        assert_eq!(got.monotonic_anchor, 50.0);
    }

    #[test]
    fn a_stamped_epoch_with_zero_elapsed_is_not_the_unstamped_clock() {
        let got = restore(json!(2000.0), json!(0.0), 1000.0, 50.0);
        assert_eq!(got.epoch, 2000.0);
        assert_eq!(got.monotonic_anchor, 50.0);
    }

    #[test]
    fn a_zero_epoch_with_stored_elapsed_keeps_the_elapsed() {
        let got = restore(json!(0.0), json!(12.0), 1000.0, 50.0);
        assert_eq!(got.elapsed_seconds, 12.0);
        assert_eq!(got.monotonic_anchor, 38.0);
    }

    #[test]
    fn the_epoch_field_is_validated_before_the_elapsed_field() {
        let error = restore_deadline_clock(
            DeadlineValue::Float(-1.0),
            DeadlineValue::Float(-1.0),
            0.0,
            0.0,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "run_started_epoch must be a finite nonnegative number"
        );
        let error = restore_deadline_clock(
            DeadlineValue::Float(1.0),
            DeadlineValue::Float(f64::NAN),
            0.0,
            0.0,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "run_deadline_elapsed_seconds must be a finite nonnegative number"
        );
    }
}
