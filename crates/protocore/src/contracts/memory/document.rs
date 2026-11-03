// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading a contract model out of a JSON document the way the reference's
//! Pydantic models read one (`Model.model_validate_json`, lax mode).
//!
//! The store contracts are Pydantic models in the reference, so a document a
//! host hands over is checked field by field, in declaration order, and every
//! problem is reported at once: one [`ErrorLine`] per failure, carrying what
//! `ValidationError.errors()` carries - the error type, the location, the
//! message, the offending input and the context. A model declares its fields
//! by implementing [`Document`]; the field kinds below ([`string`], [`integer`],
//! [`float`], [`boolean`], [`datetime`], [`enumeration`], [`object`],
//! [`list_of`], [`nullable`], [`model`]) apply Pydantic's lax coercions for
//! JSON input and its constraint checks (`ge`, `le`, `min_length`,
//! `max_length`).
//!
//! Dates are the contracts' [`Timestamp`] (`contracts::types`), read by its
//! own reader; [`datetime`] turns its faults into error lines.
//!
//! What JSON cannot carry is out of reach here and handled by the binding:
//! `NaN`/`Infinity` literals (the reference's JSON parser takes them, the JSON
//! standard does not), and integers beyond `i64`, which the reference keeps as
//! Python integers and this reader refuses as `int_parsing_size`.

use std::cmp::Ordering;
use std::fmt;

use serde::Serializer;
use serde_json::{Map, Value};

pub use crate::contracts::types::Timestamp;

/// A JSON object, in the order its keys were written.
pub type JsonObject = Map<String, Value>;

/// One step of an error's location: a field name or a list index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocItem {
    Key(String),
    Index(usize),
}

impl LocItem {
    fn to_value(&self) -> Value {
        match self {
            LocItem::Key(key) => Value::String(key.clone()),
            LocItem::Index(index) => Value::from(*index),
        }
    }
}

impl fmt::Display for LocItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LocItem::Key(key) => f.write_str(key),
            LocItem::Index(index) => write!(f, "{index}"),
        }
    }
}

/// One failure, as one entry of `ValidationError.errors()` describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorLine {
    /// Pydantic's error type (`missing`, `string_type`, `greater_than_equal`, ...).
    pub error_type: &'static str,
    pub loc: Vec<LocItem>,
    pub msg: String,
    pub input: Value,
    pub ctx: Option<JsonObject>,
}

impl ErrorLine {
    fn new(
        error_type: &'static str,
        at: &[LocItem],
        msg: impl Into<String>,
        input: &Value,
    ) -> Self {
        Self {
            error_type,
            loc: at.to_vec(),
            msg: msg.into(),
            input: input.clone(),
            ctx: None,
        }
    }

    fn with_ctx(mut self, key: &str, value: Value) -> Self {
        self.ctx
            .get_or_insert_with(Map::new)
            .insert(key.to_string(), value);
        self
    }

    /// The entry as `ValidationError.errors(include_url=False)` writes it.
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("type".into(), Value::String(self.error_type.into()));
        out.insert(
            "loc".into(),
            Value::Array(self.loc.iter().map(LocItem::to_value).collect()),
        );
        out.insert("msg".into(), Value::String(self.msg.clone()));
        out.insert("input".into(), self.input.clone());
        if let Some(ctx) = &self.ctx {
            out.insert("ctx".into(), Value::Object(ctx.clone()));
        }
        Value::Object(out)
    }
}

/// Every failure found while reading one document into the model `title`.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidationError {
    pub title: String,
    pub errors: Vec<ErrorLine>,
}

impl ValidationError {
    /// The entries as `ValidationError.errors(include_url=False)` lists them.
    pub fn errors_value(&self) -> Value {
        Value::Array(self.errors.iter().map(ErrorLine::to_value).collect())
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.errors.len();
        let plural = if count == 1 { "" } else { "s" };
        write!(f, "{count} validation error{plural} for {}", self.title)?;
        for line in &self.errors {
            let loc: Vec<String> = line.loc.iter().map(LocItem::to_string).collect();
            write!(
                f,
                "\n{}\n  {} [type={}]",
                loc.join("."),
                line.msg,
                line.error_type
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationError {}

/// A model read out of a document: its class name and its fields.
pub trait Document: Sized {
    /// The class name the reference gives the model (the error title, the
    /// `class_name` of a `model_type` error).
    const CLASS: &'static str;

    /// Read every field, in declaration order, through `fields`. Returns
    /// `None` when a field failed (the failure is recorded in `fields`).
    fn read(fields: &mut Fields<'_>) -> Option<Self>;

    /// The model's own checks after its fields (Pydantic's
    /// `model_validator(mode="after")`); the message is the `ValueError` text.
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Read `T` out of a JSON value.
pub fn validate<T: Document>(value: &Value) -> Result<T, ValidationError> {
    let mut errors = Vec::new();
    match model::<T>(value, &[], &mut errors) {
        Some(found) if errors.is_empty() => Ok(found),
        _ => Err(ValidationError {
            title: T::CLASS.to_string(),
            errors,
        }),
    }
}

/// Read `T` out of JSON text (`model_validate_json`).
pub fn validate_json<T: Document>(text: &str) -> Result<T, ValidationError> {
    match serde_json::from_str::<Value>(text) {
        Ok(value) => validate(&value),
        Err(error) => {
            let message = error.to_string();
            let line = ErrorLine::new(
                "json_invalid",
                &[],
                format!("Invalid JSON: {message}"),
                &Value::String(text.to_string()),
            )
            .with_ctx("error", Value::String(message));
            Err(ValidationError {
                title: T::CLASS.to_string(),
                errors: vec![line],
            })
        }
    }
}

/// The fields of one object being read: where it is and what failed so far.
pub struct Fields<'a> {
    object: &'a JsonObject,
    whole: &'a Value,
    at: Vec<LocItem>,
    errors: &'a mut Vec<ErrorLine>,
    failed: bool,
}

impl Fields<'_> {
    fn field_loc(&self, name: &str) -> Vec<LocItem> {
        let mut loc = self.at.clone();
        loc.push(LocItem::Key(name.to_string()));
        loc
    }

    /// A field with no default: absent is a `missing` error.
    pub fn required<T>(&mut self, name: &str, kind: impl Kind<T>) -> Option<T> {
        let loc = self.field_loc(name);
        match self.object.get(name) {
            Some(value) => {
                let found = kind.read(value, &loc, self.errors);
                self.record(found)
            }
            None => {
                self.errors.push(ErrorLine::new(
                    "missing",
                    &loc,
                    "Field required",
                    self.whole,
                ));
                self.failed = true;
                None
            }
        }
    }

    /// A field with a default, taken when the document leaves it out.
    pub fn optional<T>(
        &mut self,
        name: &str,
        default: impl FnOnce() -> T,
        kind: impl Kind<T>,
    ) -> Option<T> {
        let loc = self.field_loc(name);
        match self.object.get(name) {
            Some(value) => {
                let found = kind.read(value, &loc, self.errors);
                self.record(found)
            }
            None => Some(default()),
        }
    }

    /// A field with a `mode="before"` validator: `before` sees the raw input
    /// and either hands on the value or refuses it with a `ValueError` text.
    pub fn optional_before<T>(
        &mut self,
        name: &str,
        default: impl FnOnce() -> T,
        before: impl FnOnce(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<T>,
    ) -> Option<T> {
        let loc = self.field_loc(name);
        match self.object.get(name) {
            Some(value) => {
                let found = before(value, &loc, self.errors);
                self.record(found)
            }
            None => Some(default()),
        }
    }

    fn record<T>(&mut self, found: Option<T>) -> Option<T> {
        if found.is_none() {
            self.failed = true;
        }
        found
    }
}

/// How one field's value is read.
pub trait Kind<T> {
    fn read(&self, value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<T>;
}

impl<T, F> Kind<T> for F
where
    F: Fn(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<T>,
{
    fn read(&self, value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<T> {
        self(value, at, errors)
    }
}

fn fail<T>(errors: &mut Vec<ErrorLine>, line: ErrorLine) -> Option<T> {
    errors.push(line);
    None
}

/// A nested model (or the top-level one).
pub fn model<T: Document>(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<T> {
    let Value::Object(object) = value else {
        return fail(
            errors,
            ErrorLine::new("model_type", at, "Input should be an object", value)
                .with_ctx("class_name", Value::String(T::CLASS.into())),
        );
    };
    let mut fields = Fields {
        object,
        whole: value,
        at: at.to_vec(),
        errors,
        failed: false,
    };
    let read = T::read(&mut fields);
    let failed = fields.failed;
    if failed {
        return None;
    }
    let found = read?;
    if let Err(message) = found.check() {
        return fail(
            errors,
            ErrorLine::new("value_error", at, format!("Value error, {message}"), value)
                .with_ctx("error", Value::String(message)),
        );
    }
    Some(found)
}

/// `str`: a JSON string, nothing else.
pub fn string(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        _ => fail(
            errors,
            ErrorLine::new("string_type", at, "Input should be a valid string", value),
        ),
    }
}

/// `str` with `min_length` / `max_length` (counted in characters).
pub fn string_len(
    min_length: Option<usize>,
    max_length: Option<usize>,
) -> impl Fn(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<String> {
    move |value, at, errors| {
        let text = string(value, at, errors)?;
        let count = text.chars().count();
        if let Some(min) = min_length
            && count < min
        {
            let plural = if min == 1 { "" } else { "s" };
            return fail(
                errors,
                ErrorLine::new(
                    "string_too_short",
                    at,
                    format!("String should have at least {min} character{plural}"),
                    value,
                )
                .with_ctx("min_length", Value::from(min)),
            );
        }
        if let Some(max) = max_length
            && count > max
        {
            let plural = if max == 1 { "" } else { "s" };
            return fail(
                errors,
                ErrorLine::new(
                    "string_too_long",
                    at,
                    format!("String should have at most {max} character{plural}"),
                    value,
                )
                .with_ctx("max_length", Value::from(max)),
            );
        }
        Some(text)
    }
}

/// Strip the underscores Python's numeric literals allow between digits;
/// `None` when one stands anywhere else.
fn without_digit_underscores(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    for (index, ch) in text.char_indices() {
        if ch == '_' {
            let before = index.checked_sub(1).map(|i| bytes[i]);
            let after = bytes.get(index + 1).copied();
            let digit = |b: Option<u8>| b.is_some_and(|b| b.is_ascii_digit());
            if !(digit(before) && digit(after)) {
                return None;
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

const INT_PARSING: &str = "Input should be a valid integer, unable to parse string as an integer";
const INT_SIZE: &str = "Unable to parse input string as an integer, exceeded maximum size";

fn int_from_str(text: &str) -> Result<i64, &'static str> {
    let trimmed = text.trim();
    let cleaned = without_digit_underscores(trimmed).ok_or("int_parsing")?;
    let (sign, digits) = match cleaned.as_bytes().first() {
        Some(b'+') => ("", &cleaned[1..]),
        Some(b'-') => ("-", &cleaned[1..]),
        _ => ("", cleaned.as_str()),
    };
    // A fractional part of zeros reads as the integer before it.
    let whole = match digits.split_once('.') {
        Some((whole, frac)) if !frac.is_empty() && frac.bytes().all(|b| b == b'0') => whole,
        Some(_) => return Err("int_parsing"),
        None => digits,
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return Err("int_parsing");
    }
    format!("{sign}{whole}")
        .parse::<i64>()
        .map_err(|_| "int_parsing_size")
}

fn int_line(kind: &'static str, at: &[LocItem], value: &Value) -> ErrorLine {
    let msg = match kind {
        "int_parsing_size" => INT_SIZE,
        "int_from_float" => "Input should be a valid integer, got a number with a fractional part",
        "finite_number" => "Input should be a finite number",
        "int_type" => "Input should be a valid integer",
        _ => INT_PARSING,
    };
    ErrorLine::new(kind, at, msg, value)
}

fn int_from_f64(number: f64) -> Result<i64, &'static str> {
    if !number.is_finite() {
        return Err("finite_number");
    }
    if number.fract() != 0.0 {
        return Err("int_from_float");
    }
    // i64::MAX is not representable; the bound is the first float past it.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if !(-LIMIT..LIMIT).contains(&number) {
        return Err("int_parsing_size");
    }
    Ok(number as i64)
}

/// `int`, lax: an integral JSON number, a boolean, or a numeric string.
pub fn integer(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<i64> {
    let read = match value {
        Value::Number(number) => match number.as_i64() {
            Some(int) => Ok(int),
            None if number.is_u64() => Err("int_parsing_size"),
            None => int_from_f64(number.as_f64().unwrap_or(f64::NAN)),
        },
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::String(text) => int_from_str(text),
        _ => Err("int_type"),
    };
    match read {
        Ok(int) => Some(int),
        Err(kind) => fail(errors, int_line(kind, at, value)),
    }
}

/// How a constraint value is printed inside a message: `1.0` as `1`.
fn constraint_text(bound: f64) -> String {
    if bound.fract() == 0.0 && bound.abs() < 1e16 {
        format!("{}", bound as i64)
    } else {
        format!("{bound}")
    }
}

/// `int` with `ge`.
pub fn integer_ge(ge: i64) -> impl Fn(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<i64> {
    move |value, at, errors| {
        let int = integer(value, at, errors)?;
        if int < ge {
            return fail(
                errors,
                ErrorLine::new(
                    "greater_than_equal",
                    at,
                    format!("Input should be greater than or equal to {ge}"),
                    value,
                )
                .with_ctx("ge", Value::from(ge)),
            );
        }
        Some(int)
    }
}

/// A float in a string: underscores anywhere but at either end and never two
/// in a row (`"1_e1"`, `"0._5"`, `"-_1"` are numbers to the reference).
fn float_from_str(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.starts_with('_') || trimmed.ends_with('_') || trimmed.contains("__") {
        return None;
    }
    trimmed.replace('_', "").parse::<f64>().ok()
}

/// `float`, lax: a JSON number, a boolean, or a numeric string (`"inf"`
/// and `"nan"` included).
pub fn float(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        Value::String(text) => match float_from_str(text) {
            Some(number) => Some(number),
            None => fail(
                errors,
                ErrorLine::new(
                    "float_parsing",
                    at,
                    "Input should be a valid number, unable to parse string as a number",
                    value,
                ),
            ),
        },
        _ => fail(
            errors,
            ErrorLine::new("float_type", at, "Input should be a valid number", value),
        ),
    }
}

/// `float` with `ge` and `le`, checked as the reference checks them: `le`
/// first, so a `NaN` fails on it.
pub fn float_range(
    ge: f64,
    le: f64,
) -> impl Fn(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<f64> {
    move |value, at, errors| {
        let number = float(value, at, errors)?;
        if !matches!(
            number.partial_cmp(&le),
            Some(Ordering::Less | Ordering::Equal)
        ) {
            return fail(
                errors,
                ErrorLine::new(
                    "less_than_equal",
                    at,
                    format!(
                        "Input should be less than or equal to {}",
                        constraint_text(le)
                    ),
                    value,
                )
                .with_ctx("le", Value::from(le)),
            );
        }
        if !matches!(
            number.partial_cmp(&ge),
            Some(Ordering::Greater | Ordering::Equal)
        ) {
            return fail(
                errors,
                ErrorLine::new(
                    "greater_than_equal",
                    at,
                    format!(
                        "Input should be greater than or equal to {}",
                        constraint_text(ge)
                    ),
                    value,
                )
                .with_ctx("ge", Value::from(ge)),
            );
        }
        Some(number)
    }
}

const BOOL_PARSING: &str = "Input should be a valid boolean, unable to interpret input";

/// `bool`, lax: `true`/`false`, the numbers 0 and 1, and the strings Pydantic
/// reads as one (`"yes"`, `"off"`, `"t"`, ... in any case).
pub fn boolean(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<bool> {
    let parsing = |errors: &mut Vec<ErrorLine>| {
        fail(
            errors,
            ErrorLine::new("bool_parsing", at, BOOL_PARSING, value),
        )
    };
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            Some(_) => parsing(errors),
            None => match number.as_f64() {
                Some(0.0) => Some(false),
                Some(1.0) => Some(true),
                Some(f) if f.fract() == 0.0 => parsing(errors),
                _ => fail(
                    errors,
                    ErrorLine::new("bool_type", at, "Input should be a valid boolean", value),
                ),
            },
        },
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
            "0" | "off" | "f" | "false" | "n" | "no" => Some(false),
            _ => parsing(errors),
        },
        _ => fail(
            errors,
            ErrorLine::new("bool_type", at, "Input should be a valid boolean", value),
        ),
    }
}

/// `dict[str, Any]`: a JSON object, kept as written.
pub fn object(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<JsonObject> {
    match value {
        Value::Object(map) => Some(map.clone()),
        _ => fail(
            errors,
            ErrorLine::new("dict_type", at, "Input should be an object", value),
        ),
    }
}

/// `list[T]`: a JSON array, every item read as `T` (each failure located at
/// its index).
pub fn list_of<T>(
    item: impl Kind<T>,
) -> impl Fn(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<Vec<T>> {
    move |value, at, errors| {
        let Value::Array(items) = value else {
            return fail(
                errors,
                ErrorLine::new("list_type", at, "Input should be a valid array", value),
            );
        };
        let mut out = Vec::with_capacity(items.len());
        let mut failed = false;
        for (index, element) in items.iter().enumerate() {
            let mut loc = at.to_vec();
            loc.push(LocItem::Index(index));
            match item.read(element, &loc, errors) {
                Some(found) => out.push(found),
                None => failed = true,
            }
        }
        if failed { None } else { Some(out) }
    }
}

/// `T | None`: `null` is `None`, anything else is read as `T`.
pub fn nullable<T>(
    inner: impl Kind<T>,
) -> impl Fn(&Value, &[LocItem], &mut Vec<ErrorLine>) -> Option<Option<T>> {
    move |value, at, errors| match value {
        Value::Null => Some(None),
        _ => inner.read(value, at, errors).map(Some),
    }
}

/// A string enumeration of the reference (`StrEnum`): its values, in order.
pub trait WireEnum: Sized + Copy + 'static {
    /// Every member, in declaration order.
    const MEMBERS: &'static [Self];

    /// The member's value.
    fn value(self) -> &'static str;

    /// The member whose value is `value`.
    fn from_value(value: &str) -> Option<Self> {
        Self::MEMBERS
            .iter()
            .copied()
            .find(|member| member.value() == value)
    }
}

fn expected_values<E: WireEnum>() -> String {
    let quoted: Vec<String> = E::MEMBERS
        .iter()
        .map(|m| format!("'{}'", m.value()))
        .collect();
    match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        Some((last, _)) => last.clone(),
        None => String::new(),
    }
}

/// An enumeration field: the value of one member, exactly.
pub fn enumeration<E: WireEnum>(
    value: &Value,
    at: &[LocItem],
    errors: &mut Vec<ErrorLine>,
) -> Option<E> {
    if let Value::String(text) = value
        && let Some(member) = E::from_value(text)
    {
        return Some(member);
    }
    let expected = expected_values::<E>();
    fail(
        errors,
        ErrorLine::new("enum", at, format!("Input should be {expected}"), value)
            .with_ctx("expected", Value::String(expected)),
    )
}

/// Serialise a [`WireEnum`] as its value.
pub fn serialize_enum<E: WireEnum, S: Serializer>(
    member: &E,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(member.value())
}

// ------------------------------------------------------------------ dates

/// `datetime`: a date read by [`Timestamp::from_json`], the contracts' one
/// reader of dates, its faults as error lines.
pub fn datetime(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<Timestamp> {
    match Timestamp::from_json(value) {
        Ok(found) => Some(found),
        Err(fault) => {
            let line = ErrorLine::new(fault.kind, at, fault.to_string(), value);
            let line = if fault.detail.is_empty() {
                line
            } else {
                line.with_ctx("error", Value::String(fault.detail.into()))
            };
            fail(errors, line)
        }
    }
}

/// `Deserialize` through [`validate`], so serde reads a model with the
/// model's own rules and reports the same failures.
#[macro_export]
macro_rules! store_document_serde {
    ($($ty:ty),* $(,)?) => {$(
        impl<'de> serde::Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
                $crate::contracts::memory::document::validate::<$ty>(&value)
                    .map_err(<D::Error as serde::de::Error>::custom)
            }
        }
    )*};
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dates_report_the_reference_errors() {
        let mut errors = Vec::new();
        assert!(datetime(&json!("2026-01-01T00:00:00Z"), &[], &mut errors).is_some());
        assert_eq!(datetime(&json!("2026-02-30"), &[], &mut errors), None);
        assert_eq!(datetime(&json!(true), &[], &mut errors), None);
        assert_eq!(errors[0].error_type, "datetime_from_date_parsing");
        assert_eq!(
            errors[0].msg,
            "Input should be a valid datetime or date, day value is outside expected range"
        );
        assert_eq!(errors[1].error_type, "datetime_type");
        assert_eq!(errors[1].ctx, None);
    }

    #[test]
    fn lax_numbers_and_flags() {
        let mut errors = Vec::new();
        assert_eq!(integer(&json!(" 1_000 "), &[], &mut errors), Some(1000));
        assert_eq!(integer(&json!("1.0"), &[], &mut errors), Some(1));
        assert_eq!(integer(&json!(true), &[], &mut errors), Some(1));
        assert_eq!(float(&json!("+.5e1"), &[], &mut errors), Some(5.0));
        assert_eq!(boolean(&json!("OFF"), &[], &mut errors), Some(false));
        assert!(errors.is_empty());
        assert_eq!(integer(&json!(1.5), &[], &mut errors), None);
        assert_eq!(errors[0].error_type, "int_from_float");
    }

    #[test]
    fn a_nan_fails_the_upper_bound_first() {
        let mut errors = Vec::new();
        assert_eq!(float_range(0.0, 1.0)(&json!("nan"), &[], &mut errors), None);
        assert_eq!(errors[0].error_type, "less_than_equal");
        assert_eq!(errors[0].msg, "Input should be less than or equal to 1");
    }
}
