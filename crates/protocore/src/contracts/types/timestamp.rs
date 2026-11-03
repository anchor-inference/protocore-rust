// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// The parser follows speedate 0.17.0 (MIT, Copyright (c) 2022 Samuel
// Colvin), the date-time parser of the Pydantic version the reference pins;
// its notice is in THIRD_PARTY_LICENSES.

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

/// The smallest magnitude of a JSON integer Pydantic's parser (jiter) reads
/// as a big int rather than an `i64`: nineteen digits.
const JSON_BIG_INT_MAGNITUDE: u64 = 1_000_000_000_000_000_000;
/// A unix time whose magnitude is above this many units is in milliseconds.
const MS_WATERSHED: i64 = 20_000_000_000;
/// The same bound, for a timestamp that arrives as a float.
const MS_WATERSHED_F64: f64 = 20_000_000_000.0;
/// 9999-12-31T23:59:59 as a unix time: the latest second a timestamp may name.
const UNIX_9999: i64 = 253_402_300_799;
/// 0000-01-01T00:00:00 as a unix time: the earliest second a timestamp may name.
const UNIX_0000: i64 = -62_167_219_200;
const MICROS_PER_SECOND: u32 = 1_000_000;
const MICROS_PER_SECOND_I64: i64 = 1_000_000;
const MICROS_PER_SECOND_F64: f64 = 1_000_000.0;
const MICROS_PER_MILLI_I64: i64 = 1_000;
const MICROS_PER_MILLI_F64: f64 = 1_000.0;
const MILLIS_PER_SECOND_I64: i64 = 1_000;
const MILLIS_PER_SECOND_F64: f64 = 1_000.0;
const SECONDS_PER_MINUTE: i32 = 60;
const SECONDS_PER_HOUR: i32 = 3_600;
const SECONDS_PER_DAY: i32 = 86_400;
/// Digits of the fraction a parsed time keeps; more are cut, not rounded.
const FRACTION_DIGITS: u32 = 6;
/// The length of `YYYY-MM-DD`.
const DATE_LEN: usize = 10;
/// The shortest time part, `HH:MM`.
const TIME_MIN_LEN: usize = 5;
/// The second byte and third byte of U+2212 MINUS SIGN in UTF-8 (the first is 0xE2).
const UNICODE_MINUS: [u8; 3] = [0xE2, 0x88, 0x92];

/// Why a value is not a date-time; the text is Pydantic's.
#[derive(Clone, Debug, PartialEq, Eq)]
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

// The explanations speedate gives, word for word.
const E_TOO_SHORT: &str = "input is too short";
const E_YEAR: &str = "invalid character in year";
const E_MONTH: &str = "invalid character in month";
const E_DAY: &str = "invalid character in day";
const E_DATE_SEP: &str = "invalid date separator, expected `-`";
const E_DATETIME_SEP: &str = "invalid datetime separator, expected `T`, `t`, `_` or space";
const E_HOUR: &str = "invalid character in hour";
const E_MINUTE: &str = "invalid character in minute";
const E_SECOND: &str = "invalid character in second";
const E_TIME_SEP: &str = "invalid time separator, expected `:`";
const E_FRACTION_MISSING: &str = "second fraction digits missing after `.`";
const E_TZ_SIGN: &str = "invalid timezone sign";
const E_TZ_HOUR: &str = "invalid timezone hour";
const E_TZ_MINUTE: &str = "invalid timezone minute";
const E_MONTH_RANGE: &str = "month value is outside expected range of 1-12";
const E_DAY_RANGE: &str = "day value is outside expected range";
const E_HOUR_RANGE: &str = "hour value is outside expected range of 0-23";
const E_MINUTE_RANGE: &str = "minute value is outside expected range of 0-59";
const E_SECOND_RANGE: &str = "second value is outside expected range of 0-59";
const E_TZ_MINUTE_RANGE: &str = "timezone minute value is outside expected range of 0-59";
const E_TZ_RANGE: &str = "timezone offset must be less than 24 hours";
const E_EXTRA: &str = "unexpected extra characters at the end of the input";
const E_TOO_LARGE: &str = "dates after 9999 are not supported as unix timestamps";
const E_TOO_SMALL: &str = "dates before 0000 are not supported as unix timestamps";
const E_TIME_TOO_LARGE: &str = "numeric times may not exceed 86,399 seconds";
const E_YEAR_ZERO: &str = "year 0 is out of range";
const E_NOT_EXACT: &str = "Timestamp is not an exact date";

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
        let parsed = match parse_rfc3339(bytes) {
            Ok(parts) => Ok(parts),
            Err(error) => match parse_number(bytes) {
                Number::Int(int) => timestamp_parts(int, 0),
                Number::Float(float) => {
                    let in_millis = float.abs() > MS_WATERSHED_F64;
                    let normalised = if in_millis {
                        float / MILLIS_PER_SECOND_F64
                    } else {
                        float
                    };
                    let seconds = normalised.floor() as i64;
                    let micros =
                        ((normalised - seconds as f64) * MICROS_PER_SECOND_F64).round() as u32;
                    timestamp_parts(seconds, micros)
                }
                Number::Err => Err(error),
            },
        };
        match parsed {
            Ok(parts) => parts.into_timestamp(),
            Err(_) => match parse_date(bytes) {
                Ok((year, month, day)) => Parts::midnight(year, month, day).into_timestamp(),
                Err(date_error) => Err(TimestampError::from_date(date_error)),
            },
        }
    }

    /// A unix time given as an integer, in seconds or milliseconds.
    pub fn from_unix_int(timestamp: i64) -> Result<Self, TimestampError> {
        timestamp_parts(timestamp, 0)
            .map_err(TimestampError::parsing)
            .and_then(Parts::into_timestamp)
    }

    /// A unix time given as a float, in seconds or milliseconds.
    pub fn from_unix_float(timestamp: f64) -> Result<Self, TimestampError> {
        if timestamp.is_nan() {
            return Err(TimestampError::parsing("NaN values not permitted"));
        }
        let scale = if timestamp.abs() <= MS_WATERSHED_F64 {
            MICROS_PER_SECOND_F64
        } else {
            MICROS_PER_MILLI_F64
        };
        let micros = (timestamp.fract().abs() * scale).round() as u32;
        timestamp_parts(timestamp.floor() as i64, micros)
            .map_err(TimestampError::parsing)
            .and_then(Parts::into_timestamp)
    }
}

/// What the parser found, before Python's own range check (year 0).
struct Parts {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    micro: u32,
    offset: Option<i32>,
}

impl Parts {
    fn midnight(year: u16, month: u8, day: u8) -> Self {
        Self {
            year,
            month,
            day,
            hour: 0,
            minute: 0,
            second: 0,
            micro: 0,
            offset: None,
        }
    }

    fn into_timestamp(self) -> Result<Timestamp, TimestampError> {
        if self.year == 0 {
            return Err(TimestampError::parsing(E_YEAR_ZERO));
        }
        Timestamp::from_parts(
            i32::from(self.year),
            u32::from(self.month),
            u32::from(self.day),
            u32::from(self.hour),
            u32::from(self.minute),
            u32::from(self.second),
            self.micro,
            self.offset,
        )
        .ok_or(TimestampError::parsing(E_DAY_RANGE))
    }
}

fn digit(bytes: &[u8], index: usize, error: &'static str) -> Result<u8, &'static str> {
    match bytes.get(index) {
        Some(byte) if byte.is_ascii_digit() => Ok(byte - b'0'),
        _ => Err(error),
    }
}

/// `YYYY-MM-DD` at the start of `bytes`; nothing is said about what follows.
fn parse_date_prefix(bytes: &[u8]) -> Result<(u16, u8, u8), &'static str> {
    if bytes.len() < DATE_LEN {
        return Err(E_TOO_SHORT);
    }
    let mut year: u16 = 0;
    for index in 0..4 {
        year = year * 10 + u16::from(digit(bytes, index, E_YEAR)?);
    }
    if bytes.get(4) != Some(&b'-') {
        return Err(E_DATE_SEP);
    }
    let month = digit(bytes, 5, E_MONTH)? * 10 + digit(bytes, 6, E_MONTH)?;
    if bytes.get(7) != Some(&b'-') {
        return Err(E_DATE_SEP);
    }
    let day = digit(bytes, 8, E_DAY)? * 10 + digit(bytes, 9, E_DAY)?;
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(E_MONTH_RANGE),
    };
    if day < 1 || day > max_day {
        return Err(E_DAY_RANGE);
    }
    Ok((year, month, day))
}

/// A bare date, the lax fallback of a `datetime` field (speedate's
/// `Date::parse_bytes`): `YYYY-MM-DD` and nothing after it, or a string of
/// an integer that is a unix time at exact midnight. Its error replaces the
/// date-time error whenever the date-time could not be read.
fn parse_date(bytes: &[u8]) -> Result<(u16, u8, u8), &'static str> {
    let error = match parse_date_prefix(bytes) {
        Ok(date) if bytes.len() == DATE_LEN => return Ok(date),
        Ok(_) => E_EXTRA,
        Err(error) => error,
    };
    let Number::Int(timestamp) = parse_number(bytes) else {
        return Err(error);
    };
    let parts = timestamp_parts(timestamp, 0)?;
    if parts.hour != 0 || parts.minute != 0 || parts.second != 0 || parts.micro != 0 {
        return Err(E_NOT_EXACT);
    }
    Ok((parts.year, parts.month, parts.day))
}

fn parse_rfc3339(bytes: &[u8]) -> Result<Parts, &'static str> {
    let (year, month, day) = parse_date_prefix(bytes)?;
    match bytes.get(DATE_LEN) {
        Some(b'T' | b't' | b' ' | b'_') => {}
        _ => return Err(E_DATETIME_SEP),
    }
    let start = DATE_LEN + 1;
    if bytes.len().saturating_sub(start) < TIME_MIN_LEN {
        return Err(E_TOO_SHORT);
    }
    let hour = digit(bytes, start, E_HOUR)? * 10 + digit(bytes, start + 1, E_HOUR)?;
    if bytes.get(start + 2) != Some(&b':') {
        return Err(E_TIME_SEP);
    }
    let minute = digit(bytes, start + 3, E_MINUTE)? * 10 + digit(bytes, start + 4, E_MINUTE)?;
    if hour > 23 {
        return Err(E_HOUR_RANGE);
    }
    if minute > 59 {
        return Err(E_MINUTE_RANGE);
    }
    let mut position = start + TIME_MIN_LEN;
    let mut second = 0;
    let mut micro: u32 = 0;
    if bytes.get(position) == Some(&b':') {
        second = digit(bytes, position + 1, E_SECOND)? * 10 + digit(bytes, position + 2, E_SECOND)?;
        if second > 59 {
            return Err(E_SECOND_RANGE);
        }
        position += 3;
        if matches!(bytes.get(position), Some(b'.' | b',')) {
            position += 1;
            let mut count: u32 = 0;
            while let Some(byte) = bytes.get(position) {
                if !byte.is_ascii_digit() {
                    break;
                }
                if count < FRACTION_DIGITS {
                    micro = micro * 10 + u32::from(byte - b'0');
                }
                count += 1;
                position += 1;
            }
            if count == 0 {
                return Err(E_FRACTION_MISSING);
            }
            if count < FRACTION_DIGITS {
                micro *= 10_u32.pow(FRACTION_DIGITS - count);
            }
        }
    }
    let mut offset = None;
    if let Some(&sign_byte) = bytes.get(position) {
        position += 1;
        if sign_byte == b'Z' || sign_byte == b'z' {
            offset = Some(0);
        } else {
            let sign = match sign_byte {
                b'+' => 1,
                b'-' => -1,
                byte if byte == UNICODE_MINUS[0] => {
                    if bytes.get(position) != Some(&UNICODE_MINUS[1])
                        || bytes.get(position + 1) != Some(&UNICODE_MINUS[2])
                    {
                        return Err(E_TZ_SIGN);
                    }
                    position += 2;
                    -1
                }
                _ => return Err(E_TZ_SIGN),
            };
            let h1 = i32::from(digit(bytes, position, E_TZ_HOUR)?);
            let h2 = i32::from(digit(bytes, position + 1, E_TZ_HOUR)?);
            let m1 = match bytes.get(position + 2) {
                Some(b':') => {
                    position += 3;
                    i32::from(digit(bytes, position, E_TZ_MINUTE)?)
                }
                Some(byte) if byte.is_ascii_digit() => {
                    position += 2;
                    i32::from(byte - b'0')
                }
                _ => return Err(E_TZ_MINUTE),
            };
            let m2 = i32::from(digit(bytes, position + 1, E_TZ_MINUTE)?);
            let minute_seconds = (m1 * 10 + m2) * SECONDS_PER_MINUTE;
            if minute_seconds >= SECONDS_PER_HOUR {
                return Err(E_TZ_MINUTE_RANGE);
            }
            let value = sign * ((h1 * 10 + h2) * SECONDS_PER_HOUR + minute_seconds);
            if value.abs() >= SECONDS_PER_DAY {
                return Err(E_TZ_RANGE);
            }
            offset = Some(value);
            position += 2;
        }
    }
    if bytes.len() > position {
        return Err(E_EXTRA);
    }
    Ok(Parts {
        year,
        month,
        day,
        hour,
        minute,
        second,
        micro,
        offset,
    })
}

enum Number {
    Int(i64),
    Float(f64),
    Err,
}

/// speedate's number reading: an integer of ASCII digits with an optional
/// sign; when the first byte that is not a digit is `.`, a float in the
/// standard decimal grammar.
fn parse_number(bytes: &[u8]) -> Number {
    let (negative, digits) = match bytes {
        [b'-', rest @ ..] if !rest.is_empty() => (true, rest),
        [b'+', rest @ ..] if !rest.is_empty() => (false, rest),
        [] => return Number::Err,
        _ => (false, bytes),
    };
    let mut value: i64 = 0;
    for &byte in digits {
        if !byte.is_ascii_digit() {
            return if byte == b'.' {
                parse_float(bytes)
            } else {
                Number::Err
            };
        }
        value = value.wrapping_mul(10).wrapping_add(i64::from(byte - b'0'));
        if value < 0 {
            return Number::Err;
        }
    }
    Number::Int(if negative { -value } else { value })
}

/// `[+-]? digits* ('.' digits*)? ([eE] [+-]? digits+)?` with a digit in the mantissa.
fn parse_float(bytes: &[u8]) -> Number {
    let mut index = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let mut mantissa_digits = 0;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
        mantissa_digits += 1;
    }
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
            mantissa_digits += 1;
        }
    }
    if mantissa_digits == 0 {
        return Number::Err;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        if index == start {
            return Number::Err;
        }
    }
    if index != bytes.len() {
        return Number::Err;
    }
    match std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.parse::<f64>().ok())
    {
        Some(value) => Number::Float(value),
        None => Number::Err,
    }
}

/// speedate's `from_timestamp_with_config` in its inferring mode, UTC.
fn timestamp_parts(timestamp: i64, micro: u32) -> Result<Parts, &'static str> {
    let magnitude = timestamp.checked_abs().ok_or(E_TOO_SMALL)?;
    let (mut seconds, extra) = if magnitude <= MS_WATERSHED {
        (timestamp, 0)
    } else {
        let mut seconds = timestamp / MILLIS_PER_SECOND_I64;
        let mut micros = timestamp % MILLIS_PER_SECOND_I64 * MICROS_PER_MILLI_I64;
        if micros < 0 {
            seconds -= 1;
            micros += MICROS_PER_SECOND_I64;
        }
        (seconds, micros as u32)
    };
    let mut total = micro.checked_add(extra).ok_or(E_TIME_TOO_LARGE)?;
    if total >= MICROS_PER_SECOND {
        seconds = seconds
            .checked_add(i64::from(total / MICROS_PER_SECOND))
            .ok_or(E_TIME_TOO_LARGE)?;
        total %= MICROS_PER_SECOND;
    }
    if seconds < UNIX_0000 {
        return Err(E_TOO_SMALL);
    }
    if seconds > UNIX_9999 {
        return Err(E_TOO_LARGE);
    }
    let days = seconds.div_euclid(i64::from(SECONDS_PER_DAY));
    let second_of_day = seconds.rem_euclid(i64::from(SECONDS_PER_DAY)) as i32;
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).ok_or(E_TOO_SMALL)?;
    let date = epoch
        .checked_add_signed(chrono::TimeDelta::days(days))
        .ok_or(E_TOO_SMALL)?;
    Ok(Parts {
        year: u16::try_from(date.year()).map_err(|_| E_TOO_SMALL)?,
        month: date.month() as u8,
        day: date.day() as u8,
        hour: (second_of_day / SECONDS_PER_HOUR) as u8,
        minute: (second_of_day % SECONDS_PER_HOUR / SECONDS_PER_MINUTE) as u8,
        second: (second_of_day % SECONDS_PER_MINUTE) as u8,
        micro: total,
        offset: Some(0),
    })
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
