// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A `datetime` field of a contract model, as the reference's Pydantic reads
//! and writes it in JSON.
//!
//! [`Timestamp`] keeps what a Python `datetime` keeps: a calendar date, a
//! wall-clock time to the microsecond and, for an aware value, a fixed UTC
//! offset. A naive value (no offset) and an aware one are different values,
//! as in Python: they never compare equal and have no order between them.
//!
//! Reading ([`Timestamp::parse_str`], [`Timestamp::from_json`] and the serde
//! `Deserialize`) accepts what Pydantic accepts for a `datetime` in JSON lax
//! mode: an RFC 3339 / ISO 8601 string with `T`, `t`, `_` or a space between
//! date and time, optional seconds, a fraction after `.` or `,` cut to the
//! microsecond, an offset `Z`, `z`, `±HH:MM`, `±HHMM` (also with U+2212 as
//! the minus); a bare `YYYY-MM-DD` date, read as naive midnight; and a unix
//! time, as a JSON number or a numeric string, in seconds or - beyond
//! 2·10¹⁰ in magnitude - milliseconds, read as an aware UTC value.
//!
//! The text is read by speedate 0.17.0, the parser of the pydantic-core the
//! reference pins (2.46.4), in the configuration pydantic-core gives it:
//! fractions past the microsecond cut, a unix time read as UTC, its unit
//! inferred. What pydantic-core adds around it is here: a string that is no
//! date-time is read as a bare date, whose error then stands; a JSON integer
//! of nineteen digits or more is no date-time; a NaN float is refused; year 0
//! is the error Python's `datetime` raises.
//!
//! Writing ([`Timestamp::to_iso`], serde `Serialize`) is Pydantic's JSON form:
//! `YYYY-MM-DDTHH:MM:SS`, `.ffffff` only when the microsecond is not zero, then
//! `Z` for a zero offset, `±HH:MM` for another and nothing for a naive value.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use strum::EnumMessage;

/// The smallest magnitude of a JSON integer Pydantic's parser (jiter) reads
/// as a big int rather than an `i64`: nineteen digits.
const JSON_BIG_INT_MAGNITUDE: u64 = 1_000_000_000_000_000_000;
const MICROS_PER_SECOND: u32 = 1_000_000;
const MICROS_PER_SECOND_I64: i64 = 1_000_000;
const MICROS_PER_SECOND_F64: f64 = 1_000_000.0;
const SECONDS_PER_MINUTE: i32 = 60;
const SECONDS_PER_HOUR: i32 = 3_600;
const SECONDS_PER_DAY: i32 = 86_400;

/// Why a value is not a date-time; the text is Pydantic's.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TimestampError {
    /// Pydantic's error type: `datetime_type`, `datetime_parsing` or
    /// `datetime_from_date_parsing`.
    pub kind: &'static str,
    /// The parser's explanation (Pydantic's `ctx["error"]`), empty for `datetime_type`.
    pub detail: &'static str,
}

impl TimestampError {
    const fn parsing(detail: &'static str) -> Self {
        Self {
            kind: "datetime_parsing",
            detail,
        }
    }
    const fn from_date(detail: &'static str) -> Self {
        Self {
            kind: "datetime_from_date_parsing",
            detail,
        }
    }
    const fn wrong_type() -> Self {
        Self {
            kind: "datetime_type",
            detail: "",
        }
    }
}

impl fmt::Display for TimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.detail.is_empty() {
            f.write_str("Input should be a valid datetime")
        } else if self.kind == "datetime_from_date_parsing" {
            write!(
                f,
                "Input should be a valid datetime or date, {}",
                self.detail
            )
        } else {
            write!(f, "Input should be a valid datetime, {}", self.detail)
        }
    }
}

impl std::error::Error for TimestampError {}

/// Python's `datetime` refuses year 0, which speedate reads.
const E_YEAR_ZERO: &str = "year 0 is out of range";
/// What a parsed value out of Python's range reads as (unreachable from
/// speedate's own checks, kept so a failed conversion is never a panic).
const E_DAY_RANGE: &str = "day value is outside expected range";
/// pydantic-core refuses a NaN timestamp before speedate sees it.
const E_NAN: &str = "NaN values not permitted";

/// A Python `datetime` as Pydantic reads and writes it in JSON.
#[derive(Clone, Copy, Debug)]
pub struct Timestamp {
    /// The wall-clock date and time, to the microsecond.
    local: NaiveDateTime,
    /// Seconds east of UTC, or `None` for a naive value.
    offset: Option<i32>,
}

impl Timestamp {
    /// The current time, aware, in UTC, cut to the microsecond
    /// (`datetime.now(UTC)`).
    pub fn now_utc() -> Self {
        let now = Utc::now().naive_utc();
        let micros = now.nanosecond() / 1_000 % MICROS_PER_SECOND;
        let local = now.with_nanosecond(micros * 1_000).unwrap_or(now);
        Self {
            local,
            offset: Some(0),
        }
    }

    /// A value from its parts; `None` when a part is out of range, the
    /// microsecond is above 999 999, the offset is a day or more, or the year
    /// is 0 (which Python cannot hold).
    #[allow(clippy::too_many_arguments)]
    pub fn from_parts(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        microsecond: u32,
        offset_seconds: Option<i32>,
    ) -> Option<Self> {
        if year < 1 || microsecond >= MICROS_PER_SECOND {
            return None;
        }
        if offset_seconds.is_some_and(|value| value.abs() >= SECONDS_PER_DAY) {
            return None;
        }
        let date = NaiveDate::from_ymd_opt(year, month, day)?;
        let time = NaiveTime::from_hms_micro_opt(hour, minute, second, microsecond)?;
        Some(Self {
            local: date.and_time(time),
            offset: offset_seconds,
        })
    }

    /// The aware UTC value `micros` microseconds after the unix epoch.
    pub fn from_unix_micros(micros: i64) -> Option<Self> {
        let at = DateTime::<Utc>::from_timestamp_micros(micros)?;
        if at.year() < 1 {
            return None;
        }
        Some(Self {
            local: at.naive_utc(),
            offset: Some(0),
        })
    }

    /// The wall-clock date and time, without the offset.
    pub fn naive_local(&self) -> NaiveDateTime {
        self.local
    }

    /// Seconds east of UTC, `None` for a naive value.
    pub fn offset_seconds(&self) -> Option<i32> {
        self.offset
    }

    /// Whether the value carries an offset (Python: `tzinfo is not None`).
    pub fn is_aware(&self) -> bool {
        self.offset.is_some()
    }

    /// The instant in UTC, for an aware value.
    pub fn utc(&self) -> Option<NaiveDateTime> {
        let offset = self.offset?;
        self.local
            .checked_sub_signed(chrono::TimeDelta::seconds(i64::from(offset)))
    }

    /// Microseconds since the unix epoch, for an aware value.
    pub fn unix_micros(&self) -> Option<i64> {
        Some(self.utc()?.and_utc().timestamp_micros())
    }

    /// Seconds since the unix epoch as a float, like `datetime.timestamp()` of
    /// an aware value.
    pub fn unix_seconds_f64(&self) -> Option<f64> {
        let micros = self.unix_micros()?;
        let whole = micros.div_euclid(MICROS_PER_SECOND_I64);
        let fraction = micros.rem_euclid(MICROS_PER_SECOND_I64);
        // Python computes `(self - _EPOCH) / timedelta(seconds=1)` exactly
        // and rounds once; whole and fraction are each exact in an f64.
        Some(whole as f64 + fraction as f64 / MICROS_PER_SECOND_F64)
    }

    /// The same instant in UTC (`astimezone(UTC)`); a naive value stays as it is.
    pub fn to_utc(&self) -> Self {
        match self.utc() {
            Some(local) => Self {
                local,
                offset: Some(0),
            },
            None => *self,
        }
    }

    /// Pydantic's JSON form (see the module documentation).
    pub fn to_iso(&self) -> String {
        let mut out = self.local.format("%Y-%m-%dT%H:%M:%S").to_string();
        let micros = self.local.nanosecond() / 1_000;
        if micros != 0 {
            out.push_str(&format!(".{micros:06}"));
        }
        match self.offset {
            None => {}
            Some(0) => out.push('Z'),
            Some(offset) => {
                let sign = if offset < 0 { '-' } else { '+' };
                let magnitude = offset.abs();
                let hours = magnitude / SECONDS_PER_HOUR;
                let minutes = magnitude % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;
                let seconds = magnitude % SECONDS_PER_MINUTE;
                out.push_str(&format!("{sign}{hours:02}:{minutes:02}"));
                if seconds != 0 {
                    out.push_str(&format!(":{seconds:02}"));
                }
            }
        }
        out
    }

    /// Read a JSON value as Pydantic reads a `datetime` field in lax mode.
    pub fn from_json(value: &Value) -> Result<Self, TimestampError> {
        match value {
            Value::String(text) => Self::parse_str(text),
            Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    if int.unsigned_abs() >= JSON_BIG_INT_MAGNITUDE {
                        // Pydantic's JSON parser holds an integer of this
                        // many digits as a big int, which is no date-time.
                        return Err(TimestampError::wrong_type());
                    }
                    Self::from_unix_int(int)
                } else if number.is_u64() {
                    // An integer beyond i64 is a big int to Pydantic, and a
                    // big int is not a date-time it reads.
                    Err(TimestampError::wrong_type())
                } else {
                    Self::from_unix_float(number.as_f64().unwrap_or(f64::NAN))
                }
            }
            _ => Err(TimestampError::wrong_type()),
        }
    }

    /// Read a string: RFC 3339, else a unix time, else a bare date.
    pub fn parse_str(text: &str) -> Result<Self, TimestampError> {
        let bytes = text.as_bytes();
        match speedate::DateTime::parse_bytes_with_config(bytes, &config()) {
            Ok(parsed) => from_speedate(parsed),
            // pydantic-core's lax fallback: the string as a date, at naive
            // midnight; its error replaces the date-time error.
            Err(_) => match speedate::Date::parse_bytes(bytes) {
                Ok(date) => from_speedate(speedate::DateTime {
                    date,
                    time: speedate::Time {
                        hour: 0,
                        minute: 0,
                        second: 0,
                        microsecond: 0,
                        tz_offset: None,
                    },
                }),
                Err(error) => Err(TimestampError::from_date(explanation(&error))),
            },
        }
    }

    /// A unix time given as an integer, in seconds or milliseconds.
    pub fn from_unix_int(timestamp: i64) -> Result<Self, TimestampError> {
        speedate::DateTime::from_timestamp_with_config(timestamp, 0, &config())
            .map_err(|error| TimestampError::parsing(explanation(&error)))
            .and_then(from_speedate)
    }

    /// A unix time given as a float, in seconds or milliseconds.
    pub fn from_unix_float(timestamp: f64) -> Result<Self, TimestampError> {
        if timestamp.is_nan() {
            return Err(TimestampError::parsing(E_NAN));
        }
        speedate::DateTime::from_float_with_config(timestamp, &config())
            .map_err(|error| TimestampError::parsing(explanation(&error)))
            .and_then(from_speedate)
    }
}

/// The configuration pydantic-core reads a `datetime` with: a fraction past
/// the microsecond is cut, a unix time is UTC, its unit inferred.
fn config() -> speedate::DateTimeConfig {
    speedate::DateTimeConfig {
        timestamp_unit: speedate::TimestampUnit::Infer,
        time_config: speedate::TimeConfig {
            microseconds_precision_overflow_behavior:
                speedate::MicrosecondsPrecisionOverflowBehavior::Truncate,
            unix_timestamp_offset: Some(0),
        },
    }
}

/// speedate's explanation of a failure, word for word (Pydantic's
/// `ctx["error"]`).
fn explanation(error: &speedate::ParseError) -> &'static str {
    error.get_documentation().unwrap_or_default()
}

/// What speedate read, as a Python `datetime` holds it.
fn from_speedate(parsed: speedate::DateTime) -> Result<Timestamp, TimestampError> {
    let (date, time) = (parsed.date, parsed.time);
    if date.year == 0 {
        return Err(TimestampError::parsing(E_YEAR_ZERO));
    }
    Timestamp::from_parts(
        i32::from(date.year),
        u32::from(date.month),
        u32::from(date.day),
        u32::from(time.hour),
        u32::from(time.minute),
        u32::from(time.second),
        time.microsecond,
        time.tz_offset,
    )
    .ok_or(TimestampError::parsing(E_DAY_RANGE))
}

impl PartialEq for Timestamp {
    /// Python's `==`: two aware values are equal when they name the same
    /// instant, two naive ones when their fields are equal, and a naive value
    /// never equals an aware one.
    fn eq(&self, other: &Self) -> bool {
        match (self.offset, other.offset) {
            (None, None) => self.local == other.local,
            (Some(_), Some(_)) => self.utc() == other.utc(),
            _ => false,
        }
    }
}

impl Eq for Timestamp {}

impl PartialOrd for Timestamp {
    /// Python's order; `None` between a naive and an aware value (Python
    /// raises `TypeError`).
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match (self.offset, other.offset) {
            (None, None) => Some(self.local.cmp(&other.local)),
            (Some(_), Some(_)) => self.utc().partial_cmp(&other.utc()),
            _ => None,
        }
    }
}

impl Hash for Timestamp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.utc() {
            Some(instant) => instant.hash(state),
            None => self.local.hash(state),
        }
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_iso())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_iso())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TimestampVisitor;

        impl Visitor<'_> for TimestampVisitor {
            type Value = Timestamp;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a datetime: an ISO 8601 string or a unix time")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Timestamp, E> {
                Timestamp::parse_str(value).map_err(E::custom)
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Timestamp, E> {
                Timestamp::from_json(&Value::from(value)).map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Timestamp, E> {
                Timestamp::from_json(&Value::from(value)).map_err(E::custom)
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Timestamp, E> {
                Timestamp::from_unix_float(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_any(TimestampVisitor)
    }
}
