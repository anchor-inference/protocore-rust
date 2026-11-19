// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lax reader of a `datetime` string the binding uses where a dump is
//! read back as the type a field declares (`read_annotated`) and where a
//! host value with `isoformat()` is taken as a date-time.
//!
//! What it accepts and what it makes of it is fixed: first an RFC 3339 form
//! (`YYYY-MM-DD`, `T`, `t` or a space, `HH:MM:SS`, a fraction of one digit or
//! more cut to the nanosecond, then `Z`, `z` or `±HH:MM` with `+`, `-` or
//! U+2212, the offset under a day), moved to UTC; else, with every trailing
//! `Z` removed, the forms `%Y-%m-%dT%H:%M:%S%.f`, `%Y-%m-%dT%H:%M:%S`,
//! `%Y-%m-%d %H:%M:%S%.f` and `%Y-%m-%d %H:%M:%S` of a strftime-like reader,
//! read as UTC. That reader skips whitespace before every number, takes one
//! to four digits of a year without a sign and any number with one, one or
//! two of every other field, and reads the space of the format as any run of
//! whitespace, none included. A second of 60 is a leap second: the second
//! stays 59 and the nanosecond gains a billion, as the microsecond handed to
//! Python then drops it.

/// The years the strftime-like reader holds; outside them it refuses.
const LAX_MIN_YEAR: i64 = -262_143;
const LAX_MAX_YEAR: i64 = 262_142;
const NANOS_PER_SECOND: u32 = 1_000_000_000;
const NANOS_PER_MICRO: u32 = 1_000;
const MICROS_PER_SECOND: u32 = 1_000_000;
const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 3_600;
const SECONDS_PER_DAY: i64 = 86_400;
/// Days from 0000-03-01 to 1970-01-01 in the proleptic Gregorian calendar.
const DAYS_TO_UNIX_EPOCH: i64 = 719_468;
const DAYS_PER_ERA: i64 = 146_097;
const YEARS_PER_ERA: i64 = 400;
/// The width of `YYYY-MM-DDTHH:MM:SS`, what an RFC 3339 form starts with.
const RFC3339_HEAD: usize = 19;
/// The most digits of a fraction that count; the rest is skipped.
const FRACTION_DIGITS: usize = 9;
const FRACTION_SCALE: [u32; 10] = [
    0,
    100_000_000,
    10_000_000,
    1_000_000,
    100_000,
    10_000,
    1_000,
    100,
    10,
    1,
];

/// A date-time in UTC as the reader leaves it. `nanosecond` is a billion or
/// more for a leap second, whose `second` is 59.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaxUtc {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub nanosecond: u32,
}

impl LaxUtc {
    /// The microsecond Python's `datetime` gets: the nanosecond cut, the
    /// leap second's extra billion dropped.
    pub fn microsecond(&self) -> u32 {
        self.nanosecond / NANOS_PER_MICRO % MICROS_PER_SECOND
    }
}

impl LaxUtc {
    /// The RFC 3339 text a value is dumped as: the year with four digits
    /// (signed outside 0..=9999), a leap second as second 60, a fraction
    /// only when there is one, in milli-, micro- or nanoseconds, whichever
    /// is exact, and `Z`.
    pub fn to_rfc3339(self) -> String {
        let mut out = if (0..=9_999).contains(&self.year) {
            format!("{:04}", self.year)
        } else {
            format!("{:+05}", self.year)
        };
        let (second, nano) = if self.nanosecond >= NANOS_PER_SECOND {
            (self.second + 1, self.nanosecond - NANOS_PER_SECOND)
        } else {
            (self.second, self.nanosecond)
        };
        out.push_str(&format!(
            "-{:02}-{:02}T{:02}:{:02}:{second:02}",
            self.month, self.day, self.hour, self.minute
        ));
        if nano.is_multiple_of(1_000_000) {
            if nano != 0 {
                out.push_str(&format!(".{:03}", nano / 1_000_000));
            }
        } else if nano.is_multiple_of(1_000) {
            out.push_str(&format!(".{:06}", nano / 1_000));
        } else {
            out.push_str(&format!(".{nano:09}"));
        }
        out.push('Z');
        out
    }
}

impl serde::Serialize for LaxUtc {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339())
    }
}

/// Read `s` (see the module documentation); the error text names the input.
pub fn parse_datetime(s: &str) -> Result<LaxUtc, String> {
    if let Some(moment) = rfc3339(s) {
        return Ok(moment);
    }
    let trimmed = s.trim_end_matches('Z');
    for (separator, fraction) in [
        (Separator::Literal("T"), true),
        (Separator::Literal("T"), false),
        (Separator::Space, true),
        (Separator::Space, false),
    ] {
        if let Some(moment) = strftime_like(trimmed, separator, fraction) {
            return Ok(moment);
        }
    }
    Err(format!("invalid datetime: {s}"))
}

// ------------------------------------------------------------------ RFC 3339

fn rfc3339(s: &str) -> Option<LaxUtc> {
    let bytes = s.as_bytes();
    if bytes.len() < RFC3339_HEAD {
        return None;
    }
    let digit = |index: usize| -> Option<u32> {
        let byte = bytes[index];
        byte.is_ascii_digit().then(|| u32::from(byte - b'0'))
    };
    let pair = |index: usize| -> Option<u32> { Some(digit(index)? * 10 + digit(index + 1)?) };
    let year = digit(0)? * 1_000 + digit(1)? * 100 + digit(2)? * 10 + digit(3)?;
    if bytes[4] != b'-' {
        return None;
    }
    let month = pair(5)?;
    if bytes[7] != b'-' {
        return None;
    }
    let day = pair(8)?;
    let year = i32::try_from(year).ok()?;
    if !valid_date(i64::from(year), month, day) {
        return None;
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let hour = pair(11)?;
    if bytes[13] != b':' {
        return None;
    }
    let minute = pair(14)?;
    if bytes[16] != b':' {
        return None;
    }
    let second = pair(17)?;
    let (second, leap) = if second == 60 {
        (59, NANOS_PER_SECOND)
    } else {
        (second, 0)
    };
    let (rest, nanosecond) = if bytes.get(RFC3339_HEAD) == Some(&b'.') {
        let (rest, fraction) = fraction(&s[RFC3339_HEAD + 1..])?;
        (rest, leap + fraction)
    } else {
        (&s[RFC3339_HEAD..], leap)
    };
    if !valid_time(hour, minute, second, nanosecond) {
        return None;
    }
    let offset = rfc3339_offset(rest)?;
    let local = days_from_civil(i64::from(year), month, day) * SECONDS_PER_DAY
        + i64::from(hour) * SECONDS_PER_HOUR
        + i64::from(minute) * SECONDS_PER_MINUTE
        + i64::from(second);
    Some(from_unix_seconds(local - offset, nanosecond))
}

/// `Z`, `z` or `±HH:MM` and nothing after it, as seconds east of UTC.
fn rfc3339_offset(s: &str) -> Option<i64> {
    if let Some(b'Z' | b'z') = s.as_bytes().first() {
        return s[1..].is_empty().then_some(0);
    }
    let sign = s.chars().next()?;
    let negative = match sign {
        '+' => false,
        '-' | '\u{2212}' => true,
        _ => return None,
    };
    let s = &s[sign.len_utf8()..];
    let b = s.as_bytes();
    if b.len() < 2 || !b[0].is_ascii_digit() || !b[1].is_ascii_digit() {
        return None;
    }
    let hours = i64::from((b[0] - b'0') * 10 + (b[1] - b'0'));
    let s = s[2..].strip_prefix(':')?;
    let b = s.as_bytes();
    if b.len() < 2 || !matches!(b[0], b'0'..=b'5') || !b[1].is_ascii_digit() {
        return None;
    }
    let minutes = i64::from((b[0] - b'0') * 10 + (b[1] - b'0'));
    if !s[2..].is_empty() {
        return None;
    }
    let seconds = hours * SECONDS_PER_HOUR + minutes * SECONDS_PER_MINUTE;
    if seconds >= SECONDS_PER_DAY {
        return None;
    }
    Some(if negative { -seconds } else { seconds })
}

// ------------------------------------------------------- the strftime forms

#[derive(Clone, Copy)]
enum Separator {
    Literal(&'static str),
    /// Any run of whitespace, none included.
    Space,
}

/// `%Y-%m-%d<separator>%H:%M:%S`, then `%.f` when `with_fraction`, read as UTC.
fn strftime_like(s: &str, separator: Separator, with_fraction: bool) -> Option<LaxUtc> {
    let (s, year) = signed_number(s)?;
    let s = s.strip_prefix('-')?;
    let (s, month) = number(s.trim_start(), 2)?;
    let s = s.strip_prefix('-')?;
    let (s, day) = number(s.trim_start(), 2)?;
    let s = match separator {
        Separator::Literal(text) => s.strip_prefix(text)?,
        Separator::Space => s.trim_start(),
    };
    let (s, hour) = number(s.trim_start(), 2)?;
    let s = s.strip_prefix(':')?;
    let (s, minute) = number(s.trim_start(), 2)?;
    let s = s.strip_prefix(':')?;
    let (s, second) = number(s.trim_start(), 2)?;
    let (s, nanosecond) = match s.strip_prefix('.') {
        Some(rest) if with_fraction => {
            let (rest, value) = fraction(rest)?;
            (rest, Some(value))
        }
        _ => (s, None),
    };
    if !s.is_empty() {
        return None;
    }
    // The ranges each field is checked against as it is set.
    let year = i32::try_from(year).ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    let (month, day, hour, minute) = (month as u32, day as u32, hour as u32, minute as u32);
    if !(LAX_MIN_YEAR..=LAX_MAX_YEAR).contains(&i64::from(year))
        || !valid_date(i64::from(year), month, day)
    {
        return None;
    }
    let (second, leap) = if second == 60 {
        (59, NANOS_PER_SECOND)
    } else {
        (second as u32, 0)
    };
    let nanosecond = leap + nanosecond.unwrap_or(0);
    if !valid_time(hour, minute, second, nanosecond) {
        return None;
    }
    Some(LaxUtc {
        year,
        month,
        day,
        hour,
        minute,
        second,
        nanosecond,
    })
}

/// A year: whitespace skipped, then `-` or `+` and any number of digits, or
/// one to four digits.
fn signed_number(s: &str) -> Option<(&str, i64)> {
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix('-') {
        let (rest, value) = number(rest, usize::MAX)?;
        Some((rest, 0i64.checked_sub(value)?))
    } else if let Some(rest) = s.strip_prefix('+') {
        number(rest, usize::MAX)
    } else {
        number(s, 4)
    }
}

/// One to `max` ASCII digits; more are left for what follows. `None` when
/// there is no digit or the number overflows an `i64`.
fn number(s: &str, max: usize) -> Option<(&str, i64)> {
    let bytes = s.as_bytes();
    let mut value = 0i64;
    let mut taken = 0;
    for &byte in bytes.iter().take(max) {
        if !byte.is_ascii_digit() {
            break;
        }
        value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
        taken += 1;
    }
    (taken > 0).then(|| (&s[taken..], value))
}

/// One digit or more of a fraction of a second, in nanoseconds; digits past
/// the ninth are skipped.
fn fraction(s: &str) -> Option<(&str, u32)> {
    let (rest, value) = number(s, FRACTION_DIGITS)?;
    let consumed = s.len() - rest.len();
    let nanos = u32::try_from(value).ok()? * FRACTION_SCALE[consumed];
    Some((rest.trim_start_matches(|c: char| c.is_ascii_digit()), nanos))
}

// ---------------------------------------------------------------- calendar

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn valid_date(year: i64, month: u32, day: u32) -> bool {
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// A time of day whose nanosecond may carry a leap second only at second 59.
fn valid_time(hour: u32, minute: u32, second: u32, nanosecond: u32) -> bool {
    hour < 24
        && minute < 60
        && second < 60
        && nanosecond < 2 * NANOS_PER_SECOND
        && (nanosecond < NANOS_PER_SECOND || second == 59)
}

/// Days from 1970-01-01 to the date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(YEARS_PER_ERA);
    let year_of_era = year.rem_euclid(YEARS_PER_ERA);
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * DAYS_PER_ERA + day_of_era - DAYS_TO_UNIX_EPOCH
}

/// The UTC date-time `seconds` after the unix epoch, with `nanosecond`.
fn from_unix_seconds(seconds: i64, nanosecond: u32) -> LaxUtc {
    let days = seconds.div_euclid(SECONDS_PER_DAY);
    let of_day = seconds.rem_euclid(SECONDS_PER_DAY);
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
    LaxUtc {
        year: year as i32,
        month,
        day,
        hour: (of_day / SECONDS_PER_HOUR) as u32,
        minute: (of_day % SECONDS_PER_HOUR / SECONDS_PER_MINUTE) as u32,
        second: (of_day % SECONDS_PER_MINUTE) as u32,
        nanosecond,
    }
}
