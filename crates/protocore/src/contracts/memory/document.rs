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
//! Dates are read by one function, [`datetime_from_json`], into
//! [`Timestamp`]: the parse is the reference's (RFC 3339 forms, a bare date,
//! a Unix timestamp in seconds or milliseconds), and the value keeps what the
//! reference keeps - the wall-clock time to the microsecond and whether it
//! had an offset, and which.
//!
//! What JSON cannot carry is out of reach here and handled by the binding:
//! `NaN`/`Infinity` literals (the reference's JSON parser takes them, the JSON
//! standard does not), and integers beyond `i64`, which the reference keeps as
//! Python integers and this reader refuses as `int_parsing_size`.

use std::cmp::Ordering;
use std::fmt;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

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

/// A date and time as the reference's models hold one: the wall-clock time
/// to the microsecond, and the offset from UTC it was given with, if any (a
/// naive time stays naive, an offset of zero is UTC).
///
/// This is the value [`datetime_from_json`] produces and the form the store
/// contracts carry; it serialises as Pydantic writes a `datetime` in JSON
/// mode (`2026-01-01T00:00:00Z`, `2026-01-01T00:00:00.500000+05:00`,
/// `2026-01-01T00:00:00` for a naive one).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Timestamp {
    /// The wall-clock time (in the offset below, when there is one).
    pub local: NaiveDateTime,
    /// Seconds east of UTC, or `None` for a naive time.
    pub offset_seconds: Option<i32>,
}

impl Timestamp {
    /// A naive time.
    pub fn naive(local: NaiveDateTime) -> Self {
        Self {
            local,
            offset_seconds: None,
        }
    }

    /// A time in UTC.
    pub fn utc(local: NaiveDateTime) -> Self {
        Self {
            local,
            offset_seconds: Some(0),
        }
    }

    /// The text Pydantic writes for this time in JSON mode.
    pub fn to_json_text(&self) -> String {
        let t = &self.local;
        let mut out = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            t.year(),
            t.month(),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        );
        let micro = t.nanosecond() / 1_000;
        if micro != 0 {
            out.push_str(&format!(".{micro:06}"));
        }
        match self.offset_seconds {
            None => {}
            Some(0) => out.push('Z'),
            Some(offset) => {
                let sign = if offset < 0 { '-' } else { '+' };
                let minutes = offset.unsigned_abs() / 60;
                out.push_str(&format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60));
            }
        }
        out
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_json_text())
    }
}

/// Why a date could not be read, with the reference's wording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DateFault {
    TooShort,
    ExtraCharacters,
    DateSeparator,
    Year,
    Month,
    Day,
    MonthRange,
    DayRange,
}

impl DateFault {
    fn text(self) -> &'static str {
        match self {
            DateFault::TooShort => "input is too short",
            DateFault::ExtraCharacters => "unexpected extra characters at the end of the input",
            DateFault::DateSeparator => "invalid date separator, expected `-`",
            DateFault::Year => "invalid character in year",
            DateFault::Month => "invalid character in month",
            DateFault::Day => "invalid character in day",
            DateFault::MonthRange => "month value is outside expected range of 1-12",
            DateFault::DayRange => "day value is outside expected range",
        }
    }
}

fn digits(bytes: &[u8], from: usize, count: usize) -> Option<u32> {
    let slice = bytes.get(from..from + count)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        slice
            .iter()
            .fold(0, |acc, b| acc * 10 + u32::from(b - b'0')),
    )
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `YYYY-MM-DD` at the start of `bytes`.
fn date_prefix(bytes: &[u8]) -> Result<(u32, u32, u32), DateFault> {
    if bytes.len() < 10 {
        return Err(DateFault::TooShort);
    }
    let year = digits(bytes, 0, 4).ok_or(DateFault::Year)?;
    if bytes[4] != b'-' {
        return Err(DateFault::DateSeparator);
    }
    let month = digits(bytes, 5, 2).ok_or(DateFault::Month)?;
    if bytes[7] != b'-' {
        return Err(DateFault::DateSeparator);
    }
    let day = digits(bytes, 8, 2).ok_or(DateFault::Day)?;
    if !(1..=12).contains(&month) {
        return Err(DateFault::MonthRange);
    }
    if day == 0 || day > days_in_month(year, month) {
        return Err(DateFault::DayRange);
    }
    Ok((year, month, day))
}

/// `YYYY-MM-DD[T ]HH:MM[:SS[.ffffff]][Z|±HH[:]MM]`, the whole input.
struct Parts {
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    micro: u32,
    offset: Option<i32>,
}

fn rfc3339(bytes: &[u8]) -> Option<Parts> {
    let (year, month, day) = date_prefix(bytes).ok()?;
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ' | b'_')) {
        return None;
    }
    let hour = digits(bytes, 11, 2)?;
    if bytes.get(13) != Some(&b':') {
        return None;
    }
    let minute = digits(bytes, 14, 2)?;
    let mut pos = 16;
    let mut second = 0;
    let mut micro = 0;
    if bytes.get(pos) == Some(&b':') {
        second = digits(bytes, pos + 1, 2)?;
        pos += 3;
        if matches!(bytes.get(pos), Some(b'.' | b',')) {
            pos += 1;
            let start = pos;
            while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                pos += 1;
            }
            if pos == start {
                return None;
            }
            let taken = &bytes[start..(start + 6).min(pos)];
            micro = taken
                .iter()
                .fold(0, |acc, b| acc * 10 + u32::from(b - b'0'));
            micro *= 10u32.pow(6 - taken.len() as u32);
        }
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let offset = match bytes.get(pos) {
        None => None,
        Some(b'Z' | b'z') => {
            pos += 1;
            Some(0)
        }
        Some(sign @ (b'+' | b'-')) => {
            let negative = *sign == b'-';
            let hours = digits(bytes, pos + 1, 2)?;
            pos += 3;
            if bytes.get(pos) == Some(&b':') {
                pos += 1;
            }
            let minutes = digits(bytes, pos, 2)?;
            pos += 2;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let total = (hours * 3600 + minutes * 60) as i32;
            Some(if negative { -total } else { total })
        }
        Some(_) => return None,
    };
    if pos != bytes.len() {
        return None;
    }
    Some(Parts {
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

/// Seconds since the epoch of the latest time a Unix timestamp may name
/// (9999-12-31T23:59:59Z).
const TIMESTAMP_MAX_SECONDS: i64 = 253_402_300_799;
/// Seconds since the epoch of 0000-01-01T00:00:00Z, the earliest.
const TIMESTAMP_MIN_SECONDS: i64 = -62_167_219_200;
/// A timestamp larger than this in magnitude counts milliseconds.
const TIMESTAMP_MS_WATERSHED: f64 = 2e10;
const TOO_LARGE: &str = "dates after 9999 are not supported as unix timestamps";
const TOO_SMALL: &str = "dates before 0000 are not supported as unix timestamps";
const YEAR_ZERO: &str = "year 0 is out of range";

/// A Unix timestamp (seconds, or milliseconds past the watershed) as a UTC time.
fn from_timestamp(number: f64) -> Result<Timestamp, &'static str> {
    let (seconds, micro) = if number.abs() > TIMESTAMP_MS_WATERSHED {
        let seconds = (number / 1000.0).floor();
        let micro = ((number - seconds * 1000.0) * 1000.0).round();
        (seconds, micro)
    } else {
        let seconds = number.floor();
        (seconds, ((number - seconds) * 1e6).round())
    };
    if seconds > TIMESTAMP_MAX_SECONDS as f64 {
        return Err(TOO_LARGE);
    }
    if seconds < TIMESTAMP_MIN_SECONDS as f64 {
        return Err(TOO_SMALL);
    }
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .ok_or(TOO_SMALL)?;
    let local = epoch + Duration::seconds(seconds as i64) + Duration::microseconds(micro as i64);
    if local.year() == 0 {
        return Err(YEAR_ZERO);
    }
    Ok(Timestamp::utc(local))
}

/// A string that reads as a number, for a timestamp in a string: an integer
/// that fits `i64`, or a number with a fraction or an exponent.
fn numeric_text(text: &str) -> Option<f64> {
    let looks_numeric = !text.is_empty()
        && text.bytes().any(|b| b.is_ascii_digit())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'));
    if !looks_numeric {
        return None;
    }
    if !text.bytes().any(|b| matches!(b, b'.' | b'e' | b'E')) {
        return text.parse::<i64>().ok().map(|int| int as f64);
    }
    text.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn build(
    year: u32,
    month: u32,
    day: u32,
    h: u32,
    m: u32,
    s: u32,
    micro: u32,
) -> Result<NaiveDateTime, &'static str> {
    if year == 0 {
        return Err(YEAR_ZERO);
    }
    NaiveDate::from_ymd_opt(year as i32, month, day)
        .and_then(|d| d.and_hms_micro_opt(h, m, s, micro))
        .ok_or(DateFault::DayRange.text())
}

/// Why a value is not a date, as the reference reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateTimeFault {
    /// `datetime_type`: neither a string nor a number.
    Type,
    /// `datetime_parsing`: a timestamp (or a year) out of range.
    Parsing(&'static str),
    /// `datetime_from_date_parsing`: a string that is no date either.
    FromDateParsing(&'static str),
}

/// The one place a date is read out of a JSON value.
pub fn datetime_from_json(value: &Value) -> Result<Timestamp, DateTimeFault> {
    match value {
        Value::Number(number) => {
            from_timestamp(number.as_f64().unwrap_or(f64::NAN)).map_err(DateTimeFault::Parsing)
        }
        Value::String(text) => {
            let bytes = text.as_bytes();
            if let Some(p) = rfc3339(bytes) {
                let local = build(p.year, p.month, p.day, p.hour, p.minute, p.second, p.micro)
                    .map_err(DateTimeFault::Parsing)?;
                return Ok(Timestamp {
                    local,
                    offset_seconds: p.offset,
                });
            }
            // A timestamp out of range in a string is reported as the
            // reference's date reading reports it: an integer by its range,
            // anything else as the date it is not.
            if let Some(number) = numeric_text(text) {
                match from_timestamp(number) {
                    Ok(found) => return Ok(found),
                    Err(why) if text.parse::<i64>().is_ok() => {
                        return Err(DateTimeFault::FromDateParsing(why));
                    }
                    Err(_) => {}
                }
            }
            match date_prefix(bytes) {
                Err(fault) => Err(DateTimeFault::FromDateParsing(fault.text())),
                Ok(_) if bytes.len() > 10 => Err(DateTimeFault::FromDateParsing(
                    DateFault::ExtraCharacters.text(),
                )),
                Ok((y, mo, d)) => build(y, mo, d, 0, 0, 0, 0)
                    .map(Timestamp::naive)
                    .map_err(DateTimeFault::Parsing),
            }
        }
        _ => Err(DateTimeFault::Type),
    }
}

/// `datetime`: what [`datetime_from_json`] reads, its faults as error lines.
pub fn datetime(value: &Value, at: &[LocItem], errors: &mut Vec<ErrorLine>) -> Option<Timestamp> {
    match datetime_from_json(value) {
        Ok(found) => Some(found),
        Err(DateTimeFault::Type) => fail(
            errors,
            ErrorLine::new(
                "datetime_type",
                at,
                "Input should be a valid datetime",
                value,
            ),
        ),
        Err(DateTimeFault::Parsing(why)) => fail(
            errors,
            ErrorLine::new(
                "datetime_parsing",
                at,
                format!("Input should be a valid datetime, {why}"),
                value,
            )
            .with_ctx("error", Value::String(why.into())),
        ),
        Err(DateTimeFault::FromDateParsing(why)) => fail(
            errors,
            ErrorLine::new(
                "datetime_from_date_parsing",
                at,
                format!("Input should be a valid datetime or date, {why}"),
                value,
            )
            .with_ctx("error", Value::String(why.into())),
        ),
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

    fn dt(value: Value) -> Result<String, DateTimeFault> {
        datetime_from_json(&value).map(|t| t.to_json_text())
    }

    #[test]
    fn reads_dates_as_the_reference_does() {
        assert_eq!(
            dt(json!("2026-01-01T00:00:00Z")).unwrap(),
            "2026-01-01T00:00:00Z"
        );
        assert_eq!(
            dt(json!("2026-01-01 00:00")).unwrap(),
            "2026-01-01T00:00:00"
        );
        assert_eq!(
            dt(json!("2026-01-01T00:00:00,5+0530")).unwrap(),
            "2026-01-01T00:00:00.500000+05:30"
        );
        assert_eq!(
            dt(json!("2026-01-01T00:00:00-00:00")).unwrap(),
            "2026-01-01T00:00:00Z"
        );
        assert_eq!(dt(json!("2024-02-29")).unwrap(), "2024-02-29T00:00:00");
        assert_eq!(
            dt(json!(1_700_000_000_123_i64)).unwrap(),
            "2023-11-14T22:13:20.123000Z"
        );
        assert_eq!(dt(json!("1.5e3")).unwrap(), "1970-01-01T00:25:00Z");
        assert_eq!(
            dt(json!("2026-02-30T00:00:00")),
            Err(DateTimeFault::FromDateParsing(
                "day value is outside expected range"
            ))
        );
        assert_eq!(dt(json!(true)), Err(DateTimeFault::Type));
        assert_eq!(dt(json!(1e20)), Err(DateTimeFault::Parsing(TOO_LARGE)));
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
