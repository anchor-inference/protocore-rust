// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading a document as `LoopConstants`, and the checks of one field.
//!
//! The reference validates a mapping with Pydantic in lax mode, so a value of
//! a neighbouring type is taken where Pydantic takes it - the coercions of
//! `contracts::types::lax`, the crate's one set. Anything else is the error
//! Pydantic reports, with its type and its message. A field the document
//! leaves out takes its default, and a name the class does not declare is
//! refused (`extra="forbid"`).

use std::borrow::Cow;
use std::fmt;

use serde_json::{Map, Value};

use crate::contracts::types::lax::{self, Fault};

/// One thing wrong with a document or a value, as Pydantic reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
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
#[non_exhaustive]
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

/// Up to this many entries a document is searched entry by entry.
const SHORT_DOCUMENT: usize = 8;

/// The fields of one document, taken out one by one.
///
/// A taken field is marked rather than removed: removing a key from the front
/// of an ordered map shifts every key after it, which made reading a whole
/// document quadratic in its length.
pub(crate) struct Reader {
    /// The document's entries in its order; `None` once taken.
    entries: Vec<(Cow<'static, str>, Option<Value>)>,
    /// Where the next field is looked for first: a document in the order
    /// the class declares its fields is read front to back.
    cursor: usize,
    /// Every entry by name, built the first time the cursor misses.
    position: Option<std::collections::HashMap<String, usize>>,
    /// How many entries are not taken yet: none left, nothing is looked up.
    left: usize,
    pub(crate) errors: Vec<FieldError>,
}

impl Reader {
    pub(crate) fn new(document: Map<String, Value>) -> Self {
        Self::from_entries(
            document
                .into_iter()
                .map(|(name, value)| (Cow::Owned(name), value))
                .collect(),
        )
    }

    /// A reader of `entries`, a document's fields in its order (each name
    /// once), without a map built over them first.
    pub(crate) fn from_entries(entries: Vec<(Cow<'static, str>, Value)>) -> Self {
        let entries: Vec<(Cow<'static, str>, Option<Value>)> = entries
            .into_iter()
            .map(|(name, value)| (name, Some(value)))
            .collect();
        Self {
            left: entries.len(),
            entries,
            cursor: 0,
            position: None,
            errors: Vec::new(),
        }
    }

    /// What is left after every declared field was taken: names the class
    /// does not declare, each an error.
    pub(crate) fn finish(mut self) -> Vec<FieldError> {
        for (name, _) in self.entries.iter().filter(|(_, value)| value.is_some()) {
            self.errors.push(FieldError::on(
                name,
                "extra_forbidden",
                "Extra inputs are not permitted",
            ));
        }
        self.errors
    }

    fn find(&mut self, name: &str) -> Option<usize> {
        if self.left == 0 {
            return None;
        }
        if self
            .entries
            .get(self.cursor)
            .is_some_and(|(key, _)| key == name)
        {
            return Some(self.cursor);
        }
        let entries = &self.entries;
        // A short document (the few fields an update names) is looked
        // through: cheaper than hashing every declared name to miss.
        if entries.len() <= SHORT_DOCUMENT {
            return entries.iter().position(|(key, _)| key == name);
        }
        self.position
            .get_or_insert_with(|| {
                entries
                    .iter()
                    .enumerate()
                    .map(|(index, (key, _))| (key.to_string(), index))
                    .collect()
            })
            .get(name)
            .copied()
    }

    fn take<T>(
        &mut self,
        name: &str,
        default: T,
        read: impl FnOnce(&Value) -> Result<T, FieldError>,
    ) -> T {
        let Some(value) = self.find(name).and_then(|index| {
            self.cursor = index + 1;
            self.entries[index].1.take()
        }) else {
            return default;
        };
        self.left -= 1;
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

fn field_fault(name: &str, fault: Fault) -> FieldError {
    FieldError::on(name, fault.kind, fault.msg)
}

fn lax_int(name: &str, value: &Value) -> Result<i64, FieldError> {
    lax::int_from_value(value).map_err(|fault| field_fault(name, fault))
}

fn lax_float(name: &str, value: &Value) -> Result<f64, FieldError> {
    lax::float_from_value(value).map_err(|fault| field_fault(name, fault))
}

fn lax_bool(name: &str, value: &Value) -> Result<bool, FieldError> {
    lax::bool_from_value(value).map_err(|fault| field_fault(name, fault))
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
