// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How the contracts read JSON the way the reference's Pydantic models read
//! it (lax mode, JSON input), in one place.
//!
//! * The scalar coercions of `int`, `float` and `bool`
//!   ([`int_from_value`], [`float_from_value`], [`bool_from_value`]), each
//!   failing with the [`Fault`] Pydantic reports - its error type and
//!   message. The rules are pydantic-core's (2.46, the pin's):
//!   - `int`: an integer; a float with no fraction and inside `i64`; `true` /
//!     `false`; a string, trimmed, holding a decimal integer with `_` only
//!     between digits, optionally followed by a `.` and a fraction of zeros
//!     only (`"1_000.000"`, not `"1_0.0_0"`, not `"1."`); a leading run of
//!     zeros and underscores is dropped first (`"00-9"` is -9, as there;
//!     the rarer forms of a sign after that run, `"0-_1"`, `"0-00"`, are
//!     not repeated).
//!   - `float`: a number; `true` / `false`; a string Rust's float parser reads
//!     once trimmed (`inf`, `infinity`, `nan` in any case, with a sign), or,
//!     failing that, the untrimmed string with its underscores removed when
//!     none starts or ends it and no two stand together (`"1_e1"` is 10.0,
//!     `" 1_0 "` is not a number).
//!   - `bool`: `true` / `false`; the numbers 0 and 1 (another integer, or a
//!     float that is one inside `i64`, is unparsable; any other float is the
//!     wrong type); the strings
//!     `0`, `1`, `t`, `f`, `y`, `n`, `true`, `false`, `yes`, `no`, `on`,
//!     `off` in any case and untrimmed.
//! * The same coercions as serde `deserialize_with` functions ([`int`],
//!   [`float`], [`boolean`] and their `opt_` forms), for models read by
//!   serde's derive.
//! * The reader of a whole document with every failure reported as
//!   `ValidationError.errors()` reports it ([`document`]), for models read
//!   field by field.
//! * Python's own `int()` / `float()` of a string ([`python_int`],
//!   [`python_float`]), which the reference calls on values that are not
//!   model fields; their rules differ from Pydantic's.
//!
//! Integers are `i64`: a value past it, which the reference keeps as a
//! Python `int`, is refused as `int_parsing_size`.

pub mod document;

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// A failed coercion: Pydantic's error type and its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Fault {
    /// Pydantic's error type (`int_parsing`, `string_type`, ...).
    pub kind: &'static str,
    /// Pydantic's message for it.
    pub msg: &'static str,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.msg)
    }
}

impl std::error::Error for Fault {}

impl From<Fault> for String {
    fn from(fault: Fault) -> Self {
        fault.msg.to_string()
    }
}

const INT_TYPE: Fault = Fault {
    kind: "int_type",
    msg: "Input should be a valid integer",
};
const INT_PARSING: Fault = Fault {
    kind: "int_parsing",
    msg: "Input should be a valid integer, unable to parse string as an integer",
};
const INT_PARSING_SIZE: Fault = Fault {
    kind: "int_parsing_size",
    msg: "Unable to parse input string as an integer, exceeded maximum size",
};
const INT_FROM_FLOAT: Fault = Fault {
    kind: "int_from_float",
    msg: "Input should be a valid integer, got a number with a fractional part",
};
const FINITE_NUMBER: Fault = Fault {
    kind: "finite_number",
    msg: "Input should be a finite number",
};
const FLOAT_TYPE: Fault = Fault {
    kind: "float_type",
    msg: "Input should be a valid number",
};
const FLOAT_PARSING: Fault = Fault {
    kind: "float_parsing",
    msg: "Input should be a valid number, unable to parse string as a number",
};
const BOOL_TYPE: Fault = Fault {
    kind: "bool_type",
    msg: "Input should be a valid boolean",
};
const BOOL_PARSING: Fault = Fault {
    kind: "bool_parsing",
    msg: "Input should be a valid boolean, unable to interpret input",
};

/// The first float past `i64::MAX` (which a float cannot hold exactly).
const I64_FLOAT_LIMIT: f64 = 9_223_372_036_854_775_808.0;

// ------------------------------------------------------------- coercions

/// The `int` coercion of one JSON value.
pub fn int_from_value(value: &Value) -> Result<i64, Fault> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => match number.as_i64() {
            Some(int) => Ok(int),
            None if number.is_u64() => Err(INT_PARSING_SIZE),
            None => int_from_f64(number.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(text) => int_from_str(text),
        _ => Err(INT_TYPE),
    }
}

fn int_from_f64(number: f64) -> Result<i64, Fault> {
    if !number.is_finite() {
        return Err(FINITE_NUMBER);
    }
    if number.fract() != 0.0 {
        return Err(INT_FROM_FLOAT);
    }
    if !(-I64_FLOAT_LIMIT..I64_FLOAT_LIMIT).contains(&number) {
        return Err(INT_PARSING_SIZE);
    }
    // Integral and inside the range: the conversion is exact.
    #[allow(clippy::cast_possible_truncation)]
    Ok(number as i64)
}

/// Pydantic's `int` of a string: trimmed, a decimal integer with `_` between
/// digits, or such an integer followed by `.` and a non-empty run of zeros.
/// A leading run of zeros and underscores goes first, up to the digit or
/// sign after it, as pydantic-core strips it (`"00-9"` is -9).
pub fn int_from_str(text: &str) -> Result<i64, Fault> {
    let trimmed = text.trim();
    let mut size = false;
    let mut read =
        |text: &str| without_leading_zeros(text).and_then(|rest| decimal_int(rest, &mut size));
    if let Some(int) = read(trimmed) {
        return Ok(int);
    }
    if let Some((whole, fraction)) = trimmed.split_once('.')
        && !fraction.is_empty()
        && fraction.bytes().all(|byte| byte == b'0')
        && let Some(int) = read(whole)
    {
        return Ok(int);
    }
    Err(if size { INT_PARSING_SIZE } else { INT_PARSING })
}

/// pydantic-core's leading-zero strip: a text that starts with `0` loses its
/// run of `0` and `_` up to the first other digit or a minus sign; a text
/// that is all such a run is `"0"` when it ends in a zero; any other
/// character after the run is not an integer.
fn without_leading_zeros(text: &str) -> Option<&str> {
    let mut chars = text.char_indices();
    if !matches!(chars.next(), Some((_, '0'))) {
        return Some(text);
    }
    for (at, ch) in chars {
        match ch {
            '0' | '_' => {}
            '1'..='9' | '-' => return Some(&text[at..]),
            _ => return None,
        }
    }
    (!text.ends_with('_')).then_some("0")
}

/// A signed decimal integer with `_` only between digits; `size` is set when
/// the text is one but does not fit `i64`.
fn decimal_int(text: &str, size: &mut bool) -> Option<i64> {
    let (sign, digits) = match text.as_bytes() {
        [b'-', rest @ ..] => ("-", rest),
        [b'+', rest @ ..] => ("", rest),
        rest => ("", rest),
    };
    let cleaned = without_digit_underscores(digits)?;
    if cleaned.is_empty() || !cleaned.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    match format!("{sign}{cleaned}").parse::<i64>() {
        Ok(int) => Some(int),
        Err(_) => {
            *size = true;
            None
        }
    }
}

/// `digits` with each `_` that stands between two ASCII digits removed;
/// `None` when an underscore stands anywhere else or a byte is not ASCII.
fn without_digit_underscores(digits: &[u8]) -> Option<String> {
    let mut out = String::with_capacity(digits.len());
    for (index, &byte) in digits.iter().enumerate() {
        if byte == b'_' {
            let before = index.checked_sub(1).and_then(|at| digits.get(at));
            let after = digits.get(index + 1);
            if !(before.is_some_and(u8::is_ascii_digit) && after.is_some_and(u8::is_ascii_digit)) {
                return None;
            }
            continue;
        }
        if !byte.is_ascii() {
            return None;
        }
        out.push(char::from(byte));
    }
    Some(out)
}

/// The `float` coercion of one JSON value.
pub fn float_from_value(value: &Value) -> Result<f64, Fault> {
    match value {
        Value::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number.as_f64().ok_or(FLOAT_TYPE),
        Value::String(text) => float_from_str(text).ok_or(FLOAT_PARSING),
        _ => Err(FLOAT_TYPE),
    }
}

/// Pydantic's `float` of a string: the trimmed text as Rust's float parser
/// reads it, else the untrimmed text without its underscores when none
/// starts or ends it and no two stand together.
pub fn float_from_str(text: &str) -> Option<f64> {
    if let Ok(number) = text.trim().parse::<f64>() {
        return Some(number);
    }
    if text.starts_with('_') || text.ends_with('_') || text.contains("__") {
        return None;
    }
    text.replace('_', "").parse::<f64>().ok()
}

/// The `bool` coercion of one JSON value.
pub fn bool_from_value(value: &Value) -> Result<bool, Fault> {
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            // Pydantic's JSON parser reads an integer of more than eighteen
            // digits as a big integer, which a bool does not take at all.
            Some(int) if int.unsigned_abs() >= 1_000_000_000_000_000_000 => Err(BOOL_TYPE),
            Some(_) => Err(BOOL_PARSING),
            None => match number.as_f64() {
                Some(0.0) => Ok(false),
                Some(1.0) => Ok(true),
                // An integral float inside `i64` is read as that integer.
                Some(float)
                    if float.fract() == 0.0
                        && (-I64_FLOAT_LIMIT..I64_FLOAT_LIMIT).contains(&float) =>
                {
                    Err(BOOL_PARSING)
                }
                _ => Err(BOOL_TYPE),
            },
        },
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            _ => Err(BOOL_PARSING),
        },
        _ => Err(BOOL_TYPE),
    }
}

// ------------------------------------------------------- Python builtins

/// The first code point of each run of ten Unicode decimal digits
/// (category Nd, Unicode 15.0 as CPython 3.12 has it), zero to nine.
const DECIMAL_ZEROS: &[u32] = &[
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66,
    0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90,
    0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0, 0x11650,
    0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x11f50, 0x16a60, 0x16ac0,
    0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e950,
    0x1fbf0,
];

/// The code points past ASCII that Python's `str.isspace()` takes.
const WIDE_SPACES: &[u32] = &[
    0x85, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004, 0x2005, 0x2006, 0x2007, 0x2008,
    0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
];

/// What CPython does to a string before `int()` / `float()` read it
/// (`_PyUnicode_TransformDecimalAndSpaceToASCII`): a decimal digit of any
/// script becomes its ASCII digit and wide whitespace a space; ASCII is kept.
/// `None` for any other character, which no number literal holds.
fn ascii_number_text(text: &str) -> Option<std::borrow::Cow<'_, str>> {
    if text.is_ascii() {
        return Some(std::borrow::Cow::Borrowed(text));
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let code = u32::from(ch);
        if ch.is_ascii() {
            out.push(ch);
        } else if WIDE_SPACES.contains(&code) {
            out.push(' ');
        } else {
            let zero = DECIMAL_ZEROS.iter().rev().find(|&&zero| zero <= code)?;
            let digit = code - zero;
            if digit > 9 {
                return None;
            }
            out.push(char::from(b'0' + digit as u8));
        }
    }
    Some(std::borrow::Cow::Owned(out))
}

/// Python's `int(text)`: surrounding whitespace, a sign and `_` between
/// digits (of any script); nothing fractional. `None` where Python raises
/// (or for a value past `i64`).
pub fn python_int(text: &str) -> Option<i64> {
    let mut size = false;
    decimal_int(ascii_number_text(text)?.trim(), &mut size)
}

/// Python's `float(text)`: surrounding whitespace, a sign, `_` between
/// digits (of any script), `inf` / `infinity` / `nan` in any case.
pub fn python_float(text: &str) -> Option<f64> {
    let ascii = ascii_number_text(text)?;
    let trimmed = ascii.trim();
    let (sign, body) = match trimmed.as_bytes() {
        [b'-', rest @ ..] => (-1.0, rest),
        [b'+', rest @ ..] => (1.0, rest),
        rest => (1.0, rest),
    };
    let lowered = std::str::from_utf8(body).ok()?.to_ascii_lowercase();
    match lowered.as_str() {
        "inf" | "infinity" => return Some(sign * f64::INFINITY),
        "nan" => return Some(f64::NAN),
        _ => {}
    }
    // One sign only, before the digits (another may follow an exponent).
    if matches!(body.first(), Some(b'+' | b'-')) {
        return None;
    }
    if !body.iter().all(|byte| {
        byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-' | b'_')
    }) {
        return None;
    }
    let cleaned = without_digit_underscores(body)?;
    if !cleaned.bytes().any(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let magnitude: f64 = cleaned.parse().ok()?;
    Some(sign * magnitude)
}

// ------------------------------------------------------- serde adapters

/// Read an `int` field.
pub fn int<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    int_from_value(&value).map_err(D::Error::custom)
}

/// Read an `int | None` field.
pub fn opt_int<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    int_from_value(&value).map(Some).map_err(D::Error::custom)
}

/// Read a `float` field.
pub fn float<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    float_from_value(&value).map_err(D::Error::custom)
}

/// Read a `float | None` field.
pub fn opt_float<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    float_from_value(&value).map(Some).map_err(D::Error::custom)
}

/// Read a `bool` field.
pub fn boolean<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = Value::deserialize(deserializer)?;
    bool_from_value(&value).map_err(D::Error::custom)
}

/// Read a `bool | None` field.
pub fn opt_boolean<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<bool>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    bool_from_value(&value).map(Some).map_err(D::Error::custom)
}

/// Read a `dict[str, int]` field.
pub fn int_map<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<indexmap::IndexMap<String, i64>, D::Error> {
    let raw = indexmap::IndexMap::<String, Value>::deserialize(deserializer)?;
    raw.into_iter()
        .map(|(key, value)| int_from_value(&value).map(|int| (key, int)))
        .collect::<Result<_, _>>()
        .map_err(D::Error::custom)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn kind<T>(read: Result<T, Fault>) -> &'static str {
        read.err().map_or("ok", |fault| fault.kind)
    }

    #[test]
    fn integers_read_as_pydantic_reads_them() {
        assert_eq!(int_from_value(&json!(" 1_000 ")), Ok(1000));
        assert_eq!(int_from_value(&json!("1_000.000")), Ok(1000));
        assert_eq!(int_from_value(&json!("\t5\n")), Ok(5));
        assert_eq!(int_from_value(&json!("0_1")), Ok(1));
        assert_eq!(int_from_value(&json!("00-9")), Ok(-9));
        assert_eq!(int_from_value(&json!("0__100")), Ok(100));
        assert_eq!(int_from_value(&json!("0.0")), Ok(0));
        assert_eq!(int_from_value(&json!(-0.0)), Ok(0));
        assert_eq!(int_from_value(&json!(true)), Ok(1));
        for refused in ["1_0.0_0", "1.", ".0", "+_1", "1__0", "1e3", "1.50", "- 1"] {
            assert_eq!(
                kind(int_from_value(&json!(refused))),
                "int_parsing",
                "{refused}"
            );
        }
        assert_eq!(kind(int_from_value(&json!(1.5))), "int_from_float");
        assert_eq!(kind(int_from_value(&json!(9.3e18))), "int_parsing_size");
        assert_eq!(
            kind(int_from_value(&json!("99999999999999999999"))),
            "int_parsing_size"
        );
        assert_eq!(kind(int_from_value(&json!([]))), "int_type");
    }

    #[test]
    fn floats_read_as_pydantic_reads_them() {
        assert_eq!(float_from_value(&json!("1_e1")), Ok(10.0));
        assert_eq!(float_from_value(&json!("0._5")), Ok(0.5));
        assert_eq!(float_from_value(&json!("-_1")), Ok(-1.0));
        assert_eq!(float_from_value(&json!(" 2.5 ")), Ok(2.5));
        assert_eq!(float_from_value(&json!("inF ")), Ok(f64::INFINITY));
        assert!(float_from_value(&json!("-nan")).is_ok_and(f64::is_nan));
        for refused in [" 1_0 ", "_1", "1_", "1__0", "1e", "0x1p3", "+", "e3"] {
            assert_eq!(
                kind(float_from_value(&json!(refused))),
                "float_parsing",
                "{refused}"
            );
        }
        assert_eq!(kind(float_from_value(&json!(null))), "float_type");
    }

    #[test]
    fn flags_read_as_pydantic_reads_them() {
        assert_eq!(bool_from_value(&json!("YES")), Ok(true));
        assert_eq!(bool_from_value(&json!(-0.0)), Ok(false));
        assert_eq!(kind(bool_from_value(&json!(" yes "))), "bool_parsing");
        assert_eq!(kind(bool_from_value(&json!(2))), "bool_parsing");
        assert_eq!(kind(bool_from_value(&json!(2.0))), "bool_parsing");
        assert_eq!(kind(bool_from_value(&json!(0.5))), "bool_type");
        assert_eq!(kind(bool_from_value(&json!(9.3e18))), "bool_type");
        // Pydantic 2.13.4 over JSON: eighteen digits are an integer, nineteen
        // a big integer.
        assert_eq!(
            kind(bool_from_value(&json!(999_999_999_999_999_999_i64))),
            "bool_parsing"
        );
        assert_eq!(
            kind(bool_from_value(&json!(1_000_000_000_000_000_000_i64))),
            "bool_type"
        );
        assert_eq!(kind(bool_from_value(&json!(i64::MAX))), "bool_type");
        assert_eq!(kind(bool_from_value(&json!(i64::MIN))), "bool_type");
        assert_eq!(
            kind(bool_from_value(&json!(9_223_372_036_854_775_808_u64))),
            "bool_type"
        );
        assert_eq!(kind(bool_from_value(&json!(9.2e18))), "bool_parsing");
        assert_eq!(kind(bool_from_value(&json!(null))), "bool_type");
    }

    #[test]
    fn python_builtins_keep_their_own_rules() {
        assert_eq!(python_int(" 1_0 "), Some(10));
        assert_eq!(python_int("1.0"), None);
        assert_eq!(python_float(" 1_0 "), Some(10.0));
        assert_eq!(python_float("1_e1"), None);
        assert_eq!(python_float("+-1"), None);
        assert_eq!(python_float("-Infinity"), Some(f64::NEG_INFINITY));
        // Decimal digits of any script and wide whitespace, as CPython 3.12.
        assert_eq!(python_int("\u{661}\u{662}"), Some(12));
        assert_eq!(python_int("\u{ff11}\u{ff12}"), Some(12));
        assert_eq!(python_int(" \u{a0}12\u{3000}"), Some(12));
        assert_eq!(python_int("1\u{662}_3"), Some(123));
        assert_eq!(python_int("\u{85} 7 "), Some(7));
        assert_eq!(python_int("\u{1c}12"), None);
        assert_eq!(python_int("\u{2212}1"), None);
        assert_eq!(python_int("\u{661}\u{662}.0"), None);
        assert_eq!(python_float("\u{661}.\u{665}"), Some(1.5));
        assert_eq!(python_float("\u{661}e\u{662}"), Some(100.0));
        assert_eq!(python_float("\u{661}\u{662}.0"), Some(12.0));
        assert_eq!(python_float("\u{1d7ce}"), Some(0.0));
        assert_eq!(python_float("\u{2212}1"), None);
    }
}
