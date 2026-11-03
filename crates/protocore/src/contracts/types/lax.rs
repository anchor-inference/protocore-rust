// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How a contract model's scalar fields read JSON: the coercions Pydantic's
//! lax mode makes for `int`, `float` and `bool`, as serde `deserialize_with`
//! functions. A `str` field needs none (Pydantic takes only a string there),
//! and an enum field takes only one of its values, which serde's derive does.
//!
//! * `int`: an integer; a float with no fraction; a string holding a decimal
//!   integer (surrounding whitespace, a sign, `_` between digits and a
//!   fraction of zeros allowed); `true` / `false`.
//! * `float`: a number; a string Python's `float()` reads (with `inf`,
//!   `infinity`, `nan` in any case); `true` / `false`.
//! * `bool`: `true` / `false`; the numbers 0 and 1; the strings `0`, `1`,
//!   `t`, `f`, `y`, `n`, `true`, `false`, `yes`, `no`, `on`, `off` in any case.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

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

/// The `int` coercion of one JSON value.
pub fn int_from_value(value: &Value) -> Result<i64, String> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int);
            }
            if number.is_u64() {
                return Err(
                    "Input should be a valid integer, unable to parse input as an integer".into(),
                );
            }
            let float = number.as_f64().unwrap_or(f64::NAN);
            if !float.is_finite() {
                return Err("Input should be a finite number".into());
            }
            if float.fract() != 0.0 {
                return Err(
                    "Input should be a valid integer, got a number with a fractional part".into(),
                );
            }
            if float < i64::MIN as f64 || float >= i64::MAX as f64 {
                return Err(
                    "Unable to parse input string as an integer, exceeded maximum size".into(),
                );
            }
            Ok(float as i64)
        }
        Value::String(text) => int_from_str(text).ok_or_else(|| {
            "Input should be a valid integer, unable to parse string as an integer".into()
        }),
        _ => Err("Input should be a valid integer".into()),
    }
}

/// Python's `int()` of a decimal string, with a fraction of zeros allowed.
pub fn int_from_str(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let whole = match trimmed.split_once('.') {
        Some((whole, fraction))
            if !fraction.is_empty() && fraction.bytes().all(|byte| byte == b'0') =>
        {
            whole
        }
        Some(_) => return None,
        None => trimmed,
    };
    let (negative, digits) = match whole.as_bytes() {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        rest => (false, rest),
    };
    let cleaned = without_digit_underscores(digits)?;
    if cleaned.is_empty() {
        return None;
    }
    let magnitude: i64 = cleaned.parse().ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

/// The `float` coercion of one JSON value.
pub fn float_from_value(value: &Value) -> Result<f64, String> {
    match value {
        Value::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => Ok(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => float_from_str(text).ok_or_else(|| {
            "Input should be a valid number, unable to parse string as a number".into()
        }),
        _ => Err("Input should be a valid number".into()),
    }
}

/// Python's `float()` of a string.
pub fn float_from_str(text: &str) -> Option<f64> {
    let trimmed = text.trim();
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

/// `digits` with each `_` that stands between two digits removed; `None`
/// when an underscore stands anywhere else.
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

/// The `bool` coercion of one JSON value.
pub fn bool_from_value(value: &Value) -> Result<bool, String> {
    const INVALID: &str = "Input should be a valid boolean, unable to interpret input";
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Number(number) => match number.as_f64() {
            Some(0.0) => Ok(false),
            Some(1.0) => Ok(true),
            _ => Err(INVALID.into()),
        },
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(INVALID.into()),
        },
        _ => Err("Input should be a valid boolean".into()),
    }
}
