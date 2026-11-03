// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading a document as `LoopConstants`, and the checks of one field.
//!
//! The reference validates a mapping with Pydantic in lax mode, so a value of
//! a neighbouring type is taken where Pydantic takes it: an integral float or
//! a numeric string for an `int`, `0`/`1` and the words `true`/`off`/... for a
//! `bool`, a number or a numeric string for a `float`. Anything else is the
//! error Pydantic reports, with its type and its message. A field the document
//! leaves out takes its default, and a name the class does not declare is
//! refused (`extra="forbid"`).

use std::fmt;

use serde_json::{Map, Value};

/// One thing wrong with a document or a value, as Pydantic reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    /// The field it is about; `None` for a rule relating several fields.
    pub field: Option<String>,
    /// Pydantic's error type (`greater_than`, `int_parsing`, `value_error`, ...).
    pub kind: &'static str,
    /// Pydantic's message.
    pub message: String,
}

impl FieldError {
    pub(crate) fn on(field: &str, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            field: Some(field.to_string()),
            kind,
            message: message.into(),
        }
    }

    /// A rule between fields: Pydantic reports the model validator's
    /// `ValueError` against the whole model.
    pub(crate) fn relation(message: &str) -> Self {
        Self {
            field: None,
            kind: "value_error",
            message: message.to_string(),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.field {
            Some(field) => write!(f, "{field}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// Why a document or a value is not a valid `LoopConstants`: every error, in
/// the order Pydantic reports them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopConstantsError(pub Vec<FieldError>);

impl fmt::Display for LoopConstantsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for error in &self.0 {
            if !first {
                f.write_str("; ")?;
            }
            first = false;
            write!(f, "{error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for LoopConstantsError {}

/// A closed set of text values a field may take (`Literal[...]`).
pub(crate) trait Literal: Sized + Copy + 'static {
    const VALUES: &'static [(&'static str, Self)];
}

/// The fields of one document, taken out one by one.
pub(crate) struct Reader {
    document: Map<String, Value>,
    pub(crate) errors: Vec<FieldError>,
}

impl Reader {
    pub(crate) fn new(document: Map<String, Value>) -> Self {
        Self {
            document,
            errors: Vec::new(),
        }
    }

    /// What is left after every declared field was taken: names the class
    /// does not declare, each an error.
    pub(crate) fn finish(mut self) -> Vec<FieldError> {
        for name in self.document.keys() {
            self.errors.push(FieldError::on(
                name,
                "extra_forbidden",
                "Extra inputs are not permitted",
            ));
        }
        self.errors
    }

    fn take<T>(
        &mut self,
        name: &str,
        default: T,
        read: impl FnOnce(&Value) -> Result<T, FieldError>,
    ) -> T {
        let Some(value) = self.document.shift_remove(name) else {
            return default;
        };
        match read(&value) {
            Ok(read) => read,
            Err(error) => {
                self.errors.push(error);
                default
            }
        }
    }

    pub(crate) fn int(&mut self, name: &str, default: i64) -> i64 {
        self.take(name, default, |value| lax_int(name, value))
    }

    pub(crate) fn opt_int(&mut self, name: &str, default: Option<i64>) -> Option<i64> {
        self.take(name, default, |value| match value {
            Value::Null => Ok(None),
            other => lax_int(name, other).map(Some),
        })
    }

    pub(crate) fn float(&mut self, name: &str, default: f64) -> f64 {
        self.take(name, default, |value| lax_float(name, value))
    }

    pub(crate) fn opt_float(&mut self, name: &str, default: Option<f64>) -> Option<f64> {
        self.take(name, default, |value| match value {
            Value::Null => Ok(None),
            other => lax_float(name, other).map(Some),
        })
    }

    pub(crate) fn boolean(&mut self, name: &str, default: bool) -> bool {
        self.take(name, default, |value| lax_bool(name, value))
    }

    pub(crate) fn string(&mut self, name: &str, default: String) -> String {
        self.take(name, default, |value| match value {
            Value::String(text) => Ok(text.clone()),
            _ => Err(FieldError::on(
                name,
                "string_type",
                "Input should be a valid string",
            )),
        })
    }

    pub(crate) fn strings(&mut self, name: &str, default: Vec<String>) -> Vec<String> {
        self.take(name, default, |value| {
            let Value::Array(items) = value else {
                return Err(FieldError::on(
                    name,
                    "tuple_type",
                    "Input should be a valid tuple",
                ));
            };
            items
                .iter()
                .enumerate()
                .map(|(index, item)| match item {
                    Value::String(text) => Ok(text.clone()),
                    _ => Err(FieldError::on(
                        &format!("{name}.{index}"),
                        "string_type",
                        "Input should be a valid string",
                    )),
                })
                .collect()
        })
    }

    pub(crate) fn literal<T: Literal>(&mut self, name: &str, default: T) -> T {
        self.take(name, default, |value| {
            let found = value
                .as_str()
                .and_then(|text| T::VALUES.iter().find(|(spelled, _)| *spelled == text));
            match found {
                Some((_, member)) => Ok(*member),
                None => Err(FieldError::on(
                    name,
                    "literal_error",
                    format!("Input should be {}", expected(T::VALUES)),
                )),
            }
        })
    }
}

/// `'a', 'b' or 'c'`, as Pydantic lists a closed set.
fn expected<T>(values: &[(&str, T)]) -> String {
    let quoted: Vec<String> = values.iter().map(|(text, _)| format!("'{text}'")).collect();
    match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

/// The text of a number as Python's `int()`/`float()` read it: surrounding
/// whitespace dropped, single underscores between digits allowed.
fn numeric_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let bytes = trimmed.as_bytes();
    let mut out = String::with_capacity(trimmed.len());
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'_' {
            let digit_before = index > 0 && bytes[index - 1].is_ascii_digit();
            let digit_after = bytes.get(index + 1).is_some_and(u8::is_ascii_digit);
            if !(digit_before && digit_after) {
                return None;
            }
            continue;
        }
        out.push(char::from(byte));
    }
    (!out.is_empty()).then_some(out)
}

fn lax_int(name: &str, value: &Value) -> Result<i64, FieldError> {
    let fractional = || {
        FieldError::on(
            name,
            "int_from_float",
            "Input should be a valid integer, got a number with a fractional part",
        )
    };
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int);
            }
            match number.as_f64() {
                Some(float) if !float.is_finite() => Err(FieldError::on(
                    name,
                    "finite_number",
                    "Input should be a finite number",
                )),
                Some(float) if float.fract() == 0.0 && float.abs() < 9.223_372_036_854_775e18 => {
                    // Integral and inside the range: the conversion is exact.
                    #[allow(clippy::cast_possible_truncation)]
                    Ok(float as i64)
                }
                Some(float) if float.fract() == 0.0 => Err(FieldError::on(
                    name,
                    "int_parsing_size",
                    "Unable to parse input string as an integer, exceeded maximum size",
                )),
                _ => Err(fractional()),
            }
        }
        Value::String(text) => {
            let parsing = || {
                FieldError::on(
                    name,
                    "int_parsing",
                    "Input should be a valid integer, unable to parse string as an integer",
                )
            };
            let digits = numeric_text(text).ok_or_else(parsing)?;
            if let Ok(int) = digits.parse::<i64>() {
                return Ok(int);
            }
            match digits.parse::<f64>() {
                Ok(float)
                    if float.is_finite()
                        && float.fract() == 0.0
                        && float.abs() < 9.223_372_036_854_775e18 =>
                {
                    #[allow(clippy::cast_possible_truncation)]
                    Ok(float as i64)
                }
                Ok(float) if float.is_finite() && float.fract() != 0.0 => Err(fractional()),
                _ => Err(parsing()),
            }
        }
        _ => Err(FieldError::on(
            name,
            "int_type",
            "Input should be a valid integer",
        )),
    }
}

fn lax_float(name: &str, value: &Value) -> Result<f64, FieldError> {
    match value {
        Value::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| FieldError::on(name, "float_type", "Input should be a valid number")),
        Value::String(text) => numeric_text(text)
            .and_then(|digits| parse_python_float(&digits))
            .ok_or_else(|| {
                FieldError::on(
                    name,
                    "float_parsing",
                    "Input should be a valid number, unable to parse string as a number",
                )
            }),
        _ => Err(FieldError::on(
            name,
            "float_type",
            "Input should be a valid number",
        )),
    }
}

/// `float(text)` for the spellings Python accepts, `inf` and `nan` included.
fn parse_python_float(text: &str) -> Option<f64> {
    let lowered = text.to_ascii_lowercase();
    let (sign, body) = match lowered.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, lowered.strip_prefix('+').unwrap_or(&lowered)),
    };
    match body {
        "inf" | "infinity" => Some(sign * f64::INFINITY),
        "nan" => Some(f64::NAN),
        _ if body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | '+' | '-')) =>
        {
            text.parse::<f64>().ok()
        }
        _ => None,
    }
}

fn lax_bool(name: &str, value: &Value) -> Result<bool, FieldError> {
    let parsing = |kind: &'static str| {
        FieldError::on(
            name,
            kind,
            "Input should be a valid boolean, unable to interpret input",
        )
    };
    match value {
        Value::Bool(flag) => Ok(*flag),
        Value::Number(number) => match number.as_f64() {
            Some(0.0) => Ok(false),
            Some(1.0) => Ok(true),
            _ => Err(parsing("bool_parsing")),
        },
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(parsing("bool_parsing")),
        },
        _ => Err(FieldError::on(
            name,
            "bool_type",
            "Input should be a valid boolean",
        )),
    }
}

/// A bound one field declares: the limit, and the limit as the message
/// writes it.
pub(crate) enum Bound<T> {
    Gt(T, &'static str),
    Ge(T, &'static str),
    Lt(T, &'static str),
    Le(T, &'static str),
}

/// Check `value` against the field's bounds; the first one it breaks is the
/// field's error. A comparison that is not true is a failure, so NaN fails
/// every bound, as it does in Pydantic.
pub(crate) fn check_bounds<T: PartialOrd + Copy>(
    errors: &mut Vec<FieldError>,
    name: &str,
    value: T,
    bounds: &[Bound<T>],
) {
    use std::cmp::Ordering::{Equal, Greater, Less};
    for bound in bounds {
        let (limit, text) = match *bound {
            Bound::Gt(limit, text)
            | Bound::Ge(limit, text)
            | Bound::Lt(limit, text)
            | Bound::Le(limit, text) => (limit, text),
        };
        let order = value.partial_cmp(&limit);
        let (holds, kind, relation) = match bound {
            Bound::Gt(..) => (order == Some(Greater), "greater_than", "greater than"),
            Bound::Ge(..) => (
                matches!(order, Some(Greater | Equal)),
                "greater_than_equal",
                "greater than or equal to",
            ),
            Bound::Lt(..) => (order == Some(Less), "less_than", "less than"),
            Bound::Le(..) => (
                matches!(order, Some(Less | Equal)),
                "less_than_equal",
                "less than or equal to",
            ),
        };
        if !holds {
            errors.push(FieldError::on(
                name,
                kind,
                format!("Input should be {relation} {text}"),
            ));
            return;
        }
    }
}

/// `min_length` on a text field, counted in characters as Python counts them.
pub(crate) fn check_min_length(
    errors: &mut Vec<FieldError>,
    name: &str,
    value: &str,
    minimum: usize,
) {
    if value.chars().count() < minimum {
        let unit = if minimum == 1 {
            "character"
        } else {
            "characters"
        };
        errors.push(FieldError::on(
            name,
            "string_too_short",
            format!("String should have at least {minimum} {unit}"),
        ));
    }
}

/// `int(text)` as Python reads a string: surrounding whitespace, a sign and
/// single underscores between digits; nothing fractional. `None` where Python
/// raises (or for a value past `i64`).
pub(crate) fn python_int(text: &str) -> Option<i64> {
    numeric_text(text)?.parse::<i64>().ok()
}

/// `float(text)` as Python reads a string, `inf` and `nan` included.
pub(crate) fn python_float(text: &str) -> Option<f64> {
    parse_python_float(&numeric_text(text)?)
}
