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
//! `Z` for a zero offset, `±HH:MM` for another (the seconds of an offset cut,
//! its sign kept: an offset of -59 s is `-00:00`) and nothing for a naive
//! value.
//!
//! A Python `datetime` is not text: its offset may hold seconds (and
//! microseconds, which pydantic-core rounds away), and its offset may reach
//! a whole day once rounded. No text Pydantic reads states such a value, so a
//! reader that holds one ([`Timestamp::from_python_parts`]) hands it to serde
//! beside the text it writes as ([`with_python_values`]).

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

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
const SECONDS_PER_DAY_I64: i64 = 86_400;
const MICROS_PER_DAY: i64 = 86_400_000_000;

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
    local: Civil,
    /// Seconds east of UTC, or `None` for a naive value.
    offset: Option<i32>,
}

impl Timestamp {
    /// The current time, aware, in UTC, cut to the microsecond
    /// (`datetime.now(UTC)`).
    pub fn now_utc() -> Self {
        let micros = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(since) => i64::try_from(since.as_micros()).unwrap_or(i64::MAX),
            Err(before) => {
                i64::try_from(before.duration().as_micros()).map_or(i64::MIN, |micros| -micros)
            }
        };
        Self {
            local: Civil::from_unix_micros(micros),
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
        // The calendar's range ends where Python's does; a year past it is
        // refused by the date, as `datetime` refuses it.
        if year > MAX_YEAR
            || month == 0
            || month > 12
            || day == 0
            || day > days_in_month(year, month)
        {
            return None;
        }
        if hour >= 24 || minute >= 60 || second >= 60 {
            return None;
        }
        Some(Self {
            local: Civil {
                year,
                month: month as u8,
                day: day as u8,
                hour: hour as u8,
                minute: minute as u8,
                second: second as u8,
                micro: microsecond,
            },
            offset: offset_seconds,
        })
    }

    /// A value of a Python `datetime`: its fields and its offset in whole
    /// seconds as pydantic-core reads it (`utcoffset().total_seconds()`
    /// rounded), which may reach a whole day. `None` when a part is out of
    /// range, as for [`Timestamp::from_parts`].
    #[allow(clippy::too_many_arguments)]
    pub fn from_python_parts(
        year: i32,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
        microsecond: u32,
        offset_seconds: Option<i32>,
    ) -> Option<Self> {
        if offset_seconds.is_some_and(|value| value.abs() > SECONDS_PER_DAY) {
            return None;
        }
        let mut value =
            Self::from_parts(year, month, day, hour, minute, second, microsecond, Some(0))?;
        value.offset = offset_seconds;
        Some(value)
    }

    /// The aware UTC value `micros` microseconds after the unix epoch.
    pub fn from_unix_micros(micros: i64) -> Option<Self> {
        let local = Civil::from_unix_micros(micros);
        if local.year < 1 || local.year > MAX_YEAR {
            return None;
        }
        Some(Self {
            local,
            offset: Some(0),
        })
    }

    /// The wall-clock date and time, without the offset.
    pub fn naive_local(&self) -> jiff::civil::DateTime {
        self.local.to_jiff()
    }

    /// Seconds east of UTC, `None` for a naive value.
    pub fn offset_seconds(&self) -> Option<i32> {
        self.offset
    }

    /// Whether the value carries an offset (Python: `tzinfo is not None`).
    pub fn is_aware(&self) -> bool {
        self.offset.is_some()
    }

    /// The instant in UTC as a wall clock, for an aware value; `None` too
    /// when that wall clock is past the year 9999 (a value of the last day of
    /// that year west of UTC), which a civil date-time cannot hold.
    pub fn utc(&self) -> Option<jiff::civil::DateTime> {
        let civil = self.utc_civil()?;
        (civil.year <= MAX_YEAR).then(|| civil.to_jiff())
    }

    /// Microseconds since the unix epoch, for an aware value.
    pub fn unix_micros(&self) -> Option<i64> {
        let offset = self.offset?;
        Some(self.local.local_micros() - i64::from(offset) * MICROS_PER_SECOND_I64)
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
        match self.utc_civil() {
            Some(local) => Self {
                local,
                offset: Some(0),
            },
            None => *self,
        }
    }

    /// The UTC wall clock of an aware value, at any year the instant reaches.
    fn utc_civil(&self) -> Option<Civil> {
        Some(Civil::from_unix_micros(self.unix_micros()?))
    }

    /// Pydantic's JSON form (see the module documentation).
    pub fn to_iso(&self) -> String {
        let local = &self.local;
        // A UTC wall clock of [`Timestamp::to_utc`] can reach the year 10000,
        // written with its sign as ISO 8601 asks of a year past four digits.
        let mut out = if (0..=MAX_YEAR).contains(&local.year) {
            format!("{:04}", local.year)
        } else {
            format!("{:+05}", local.year)
        };
        out.push_str(&format!(
            "-{:02}-{:02}T{:02}:{:02}:{:02}",
            local.month, local.day, local.hour, local.minute, local.second
        ));
        if local.micro != 0 {
            out.push_str(&format!(".{:06}", local.micro));
        }
        match self.offset {
            None => {}
            Some(0) => out.push('Z'),
            Some(offset) => {
                // speedate's form: the sign of the offset, then its whole
                // hours and minutes; seconds are cut.
                let sign = if offset < 0 { '-' } else { '+' };
                let magnitude = offset.abs();
                let hours = magnitude / SECONDS_PER_HOUR;
                let minutes = magnitude % SECONDS_PER_HOUR / SECONDS_PER_MINUTE;
                out.push_str(&format!("{sign}{hours:02}:{minutes:02}"));
            }
        }
        out
    }

    /// Read a JSON value as Pydantic reads a `datetime` field in lax mode
    /// (text a Python value is written as reads as that value under
    /// [`with_python_values`]).
    pub fn from_json(value: &Value) -> Result<Self, TimestampError> {
        match value {
            Value::String(text) => match python_value(text) {
                Some(held) => Ok(held),
                None => Self::parse_str(text),
            },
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
            (Some(_), Some(_)) => self.unix_micros() == other.unix_micros(),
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
            (Some(_), Some(_)) => self.unix_micros().partial_cmp(&other.unix_micros()),
            _ => None,
        }
    }
}

impl Hash for Timestamp {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.utc_civil() {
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
                if let Some(held) = python_value(value) {
                    return Ok(held);
                }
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

thread_local! {
    /// The Python values a document being read was written from, by the
    /// text it states each as ([`with_python_values`]).
    static PYTHON_VALUES: std::cell::RefCell<Vec<(String, Timestamp)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Run `read` with `values` standing for the texts they are written as.
///
/// A reader turning Python objects into a document writes a `datetime` as the
/// text Pydantic writes for it, and that text may say less than the object
/// does (the seconds of its offset, an offset of a whole day). While `read`
/// runs on this thread, serde reads such a text as the value it stands for
/// rather than as what the text alone says. Text no entry names is read as
/// always; the entries end with `read`, and a reader nested inside `read`
/// sees the outer entries too.
pub fn with_python_values<R>(values: Vec<(String, Timestamp)>, read: impl FnOnce() -> R) -> R {
    if values.is_empty() {
        return read();
    }
    let added = values.len();
    PYTHON_VALUES.with(|held| held.borrow_mut().extend(values));
    struct Pop(usize);
    impl Drop for Pop {
        fn drop(&mut self) {
            PYTHON_VALUES.with(|held| {
                let mut held = held.borrow_mut();
                let keep = held.len().saturating_sub(self.0);
                held.truncate(keep);
            });
        }
    }
    let _pop = Pop(added);
    read()
}

/// The value a text stands for under [`with_python_values`], if any.
fn python_value(text: &str) -> Option<Timestamp> {
    PYTHON_VALUES.with(|held| {
        let held = held.borrow();
        held.iter()
            .rev()
            .find(|(written, _)| written == text)
            .map(|(_, value)| *value)
    })
}

/// The last year Python's `datetime` holds.
const MAX_YEAR: i32 = 9_999;
/// Days from 0000-03-01 to 1970-01-01 in the proleptic Gregorian calendar.
const DAYS_TO_UNIX_EPOCH: i64 = 719_468;
const DAYS_PER_ERA: i64 = 146_097;
const YEARS_PER_ERA: i64 = 400;

/// A wall-clock date and time to the microsecond in the proleptic Gregorian
/// calendar. The order of the fields is the chronological order, so the
/// derived `Ord` is the calendar's; the year is not bounded, so the UTC wall
/// clock of any value Python holds is one (the year 0 or 10000 included).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Civil {
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    micro: u32,
}

impl Civil {
    /// Microseconds from the unix epoch to this wall clock read as UTC.
    fn local_micros(&self) -> i64 {
        let days = days_from_civil(self.year, u32::from(self.month), u32::from(self.day));
        let seconds = i64::from(self.hour) * i64::from(SECONDS_PER_HOUR)
            + i64::from(self.minute) * i64::from(SECONDS_PER_MINUTE)
            + i64::from(self.second);
        (days * SECONDS_PER_DAY_I64 + seconds) * MICROS_PER_SECOND_I64 + i64::from(self.micro)
    }

    /// The UTC wall clock `micros` after the unix epoch (an `i64` of
    /// microseconds spans under 300 000 years, so the year fits).
    fn from_unix_micros(micros: i64) -> Self {
        let days = micros.div_euclid(MICROS_PER_DAY);
        let of_day = micros.rem_euclid(MICROS_PER_DAY);
        let (year, month, day) = civil_from_days(days);
        let seconds = of_day / MICROS_PER_SECOND_I64;
        Self {
            year,
            month: month as u8,
            day: day as u8,
            hour: (seconds / i64::from(SECONDS_PER_HOUR)) as u8,
            minute: (seconds % i64::from(SECONDS_PER_HOUR) / i64::from(SECONDS_PER_MINUTE)) as u8,
            second: (seconds % i64::from(SECONDS_PER_MINUTE)) as u8,
            micro: (of_day % MICROS_PER_SECOND_I64) as u32,
        }
    }

    /// The same wall clock as a `jiff` civil date-time; the year is one
    /// `jiff` holds (-9999..=9999) at every caller.
    fn to_jiff(self) -> jiff::civil::DateTime {
        jiff::civil::DateTime::new(
            self.year as i16,
            self.month as i8,
            self.day as i8,
            self.hour as i8,
            self.minute as i8,
            self.second as i8,
            (self.micro * 1_000) as i32,
        )
        .unwrap_or_default()
    }
}

impl fmt::Debug for Civil {
    /// The form the wall clock had in this crate's `Debug` output before:
    /// `YYYY-MM-DDTHH:MM:SS`, a fraction in milli-, micro- or nanoseconds
    /// when there is one, a signed year outside 0..=9999.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if (0..=MAX_YEAR).contains(&self.year) {
            write!(f, "{:04}", self.year)?;
        } else {
            write!(f, "{:+05}", self.year)?;
        }
        write!(
            f,
            "-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.month, self.day, self.hour, self.minute, self.second
        )?;
        let nano = self.micro * 1_000;
        if nano == 0 {
            Ok(())
        } else if nano.is_multiple_of(1_000_000) {
            write!(f, ".{:03}", nano / 1_000_000)
        } else {
            write!(f, ".{:06}", self.micro)
        }
    }
}

/// Whether `year` of the proleptic Gregorian calendar is a leap year.
fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// The number of days of `month` (1..=12) in `year`.
fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if is_leap_year(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(YEARS_PER_ERA);
    let year_of_era = year.rem_euclid(YEARS_PER_ERA);
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * DAYS_PER_ERA + day_of_era - DAYS_TO_UNIX_EPOCH
}

/// The date `days` after 1970-01-01 (H. Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let days = days + DAYS_TO_UNIX_EPOCH;
    let era = days.div_euclid(DAYS_PER_ERA);
    let day_of_era = days.rem_euclid(DAYS_PER_ERA);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * YEARS_PER_ERA + i64::from(month <= 2);
    (year as i32, month, day)
}
