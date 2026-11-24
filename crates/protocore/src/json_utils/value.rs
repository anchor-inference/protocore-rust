// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The values the parsers return, as Python would hold them.
//!
//! `json.loads` gives `None`, `bool`, `int` of any size, `float` (NaN and
//! the infinities included), `str` (lone surrogates included), `list` and
//! `dict`. The literal rescue (`ast.literal_eval`) adds dictionary keys of
//! other hashable kinds - `{1: "a"}`, `{(1, 2): "b"}` - which Python keeps
//! as they are, so a key is a [`Key`] and compares the way Python's dict
//! does: `1`, `1.0` and `True` are one key.
//!
//! `==` on [`Value`] is Python's `==` on the values `json.loads` returns:
//! every `NaN` it returns is one object (`json.decoder.NaN`), so `nan == nan`
//! is false while `[nan] == [nan]` is true - a container compares its items
//! by identity first.

use std::hash::{Hash, Hasher};

use indexmap::IndexMap;

use super::bigint::Int;
use super::pystr::PyStr;
use crate::contracts::config::python_float_repr;

/// A `dict` as `json.loads` or `ast.literal_eval` builds it: insertion order,
/// a repeated key keeps its first place and its last value.
pub type Dict = IndexMap<Key, Value>;

/// A JSON-shaped Python value.
///
/// A value is as deep as the document it was read from (up to
/// [`super::decode::NATIVE_NESTING_LIMIT`]), so it is copied on a stack
/// [`crate::exec::stack::deep`] keeps room on, and taken apart without
/// recursion when it is dropped.
#[derive(Debug)]
pub enum Value {
    /// `None` (JSON `null`).
    None,
    /// A `bool`.
    Bool(bool),
    /// An `int` of any size.
    Int(Int),
    /// A `float`.
    Float(f64),
    /// A `str`.
    Str(PyStr),
    /// A `list`.
    List(Vec<Value>),
    /// A `dict`, in insertion order.
    Dict(Dict),
}

/// A dictionary key: every hashable value `ast.literal_eval` can produce.
#[derive(Clone, Debug)]
pub enum Key {
    /// `None`.
    None,
    /// A `bool`.
    Bool(bool),
    /// An `int`.
    Int(Int),
    /// A `float`.
    Float(f64),
    /// A `complex`: the real and the imaginary part.
    Complex(f64, f64),
    /// A `str`.
    Str(PyStr),
    /// A `bytes`.
    Bytes(Vec<u8>),
    /// `...`.
    Ellipsis,
    /// A `tuple`.
    Tuple(Vec<Key>),
}

/// How Python identifies a number as a key: `1 == 1.0 == True == 1+0j`.
#[derive(PartialEq, Eq, Hash)]
enum Number {
    Int(Int),
    /// A float that is not an integer (or not finite), by its bits.
    Float(u64),
    /// A complex number with a non-zero imaginary part.
    Complex(u64, u64),
}

fn float_bits(value: f64) -> u64 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

fn number_of_float(value: f64) -> Number {
    match Int::from_integral_f64(value) {
        Some(int) => Number::Int(int),
        None => Number::Float(float_bits(value)),
    }
}

impl Key {
    /// A string key of `text`.
    pub fn str(text: &str) -> Self {
        Self::Str(PyStr::from(text))
    }

    fn number(&self) -> Option<Number> {
        match self {
            Self::Bool(value) => Some(Number::Int(Int::Small(i64::from(*value)))),
            Self::Int(int) => Some(Number::Int(int.clone())),
            Self::Float(value) => Some(number_of_float(*value)),
            Self::Complex(real, imag) => Some(if *imag == 0.0 {
                number_of_float(*real)
            } else {
                Number::Complex(float_bits(*real), float_bits(*imag))
            }),
            _ => None,
        }
    }

    /// The text of a `str` key.
    pub fn as_pystr(&self) -> Option<&PyStr> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    /// Python's type name of the key (`type(key).__name__`).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Complex(..) => "complex",
            Self::Str(_) => "str",
            Self::Bytes(_) => "bytes",
            Self::Ellipsis => "ellipsis",
            Self::Tuple(_) => "tuple",
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        if let (Some(left), Some(right)) = (self.number(), other.number()) {
            return left == right;
        }
        match (self, other) {
            (Self::None, Self::None) | (Self::Ellipsis, Self::Ellipsis) => true,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Bytes(left), Self::Bytes(right)) => left == right,
            (Self::Tuple(left), Self::Tuple(right)) => left == right,
            _ => false,
        }
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        crate::exec::stack::deep(|| {
            if let Some(number) = self.number() {
                0u8.hash(state);
                number.hash(state);
                return;
            }
            match self {
                Self::None => 1u8.hash(state),
                Self::Ellipsis => 2u8.hash(state),
                Self::Str(text) => {
                    3u8.hash(state);
                    text.hash(state);
                }
                Self::Bytes(bytes) => {
                    4u8.hash(state);
                    bytes.hash(state);
                }
                Self::Tuple(items) => {
                    5u8.hash(state);
                    items.hash(state);
                }
                Self::Bool(_) | Self::Int(_) | Self::Float(_) | Self::Complex(..) => {}
            }
        })
    }
}

impl From<&str> for Key {
    fn from(text: &str) -> Self {
        Self::str(text)
    }
}

impl Value {
    /// A string value of `text`.
    pub fn str(text: &str) -> Self {
        Self::Str(PyStr::from(text))
    }

    /// An integer value.
    pub fn int(value: i64) -> Self {
        Self::Int(Int::Small(value))
    }

    /// Python's type name of the value (`type(value).__name__`).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
        }
    }

    /// The dictionary, when the value is one.
    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Self::Dict(dict) => Some(dict),
            _ => None,
        }
    }

    /// The list's items, when the value is a list.
    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    /// The string, when the value is one.
    pub fn as_pystr(&self) -> Option<&PyStr> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    /// Member `key` of a dict with `str` keys.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_dict()?.get(&Key::str(key))
    }

    fn real(&self) -> Option<RealRef<'_>> {
        match self {
            Self::Bool(value) => Some(RealRef::Bool(*value)),
            Self::Int(int) => Some(RealRef::Int(int)),
            Self::Float(value) => Some(RealRef::Float(*value)),
            _ => None,
        }
    }

    /// The value as `serde_json` can hold it, for code that wants plain
    /// JSON: a lone surrogate becomes U+FFFD, a non-finite float `null`, an
    /// integer past `u64`/`i64` the nearest float, and a key that is not a
    /// string the text `json.dumps` writes for it (`1`, `1.5`, `true`,
    /// `null`) or, for the kinds it refuses, the key's `repr`.
    pub fn to_serde_lossy(&self) -> serde_json::Value {
        crate::exec::stack::deep(|| match self {
            Self::None => serde_json::Value::Null,
            Self::Bool(value) => serde_json::Value::Bool(*value),
            Self::Int(Int::Small(value)) => serde_json::Value::from(*value),
            Self::Int(int) => int
                .to_f64()
                .and_then(serde_json::Number::from_f64)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            Self::Float(value) => serde_json::Number::from_f64(*value)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            Self::Str(text) => serde_json::Value::String(text.to_string_lossy().into_owned()),
            Self::List(items) => {
                serde_json::Value::Array(items.iter().map(Self::to_serde_lossy).collect())
            }
            Self::Dict(dict) => serde_json::Value::Object(
                dict.iter()
                    .map(|(key, value)| (key_text_lossy(key), value.to_serde_lossy()))
                    .collect(),
            ),
        })
    }

    /// The value of a `serde_json` value.
    pub fn from_serde(value: &serde_json::Value) -> Self {
        crate::exec::stack::deep(|| match value {
            serde_json::Value::Null => Self::None,
            serde_json::Value::Bool(flag) => Self::Bool(*flag),
            serde_json::Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    Self::Int(Int::Small(int))
                } else if let Some(uint) = number.as_u64() {
                    Self::Int(Int::from_decimal(uint.to_string().as_bytes(), false))
                } else {
                    Self::Float(number.as_f64().unwrap_or(f64::NAN))
                }
            }
            serde_json::Value::String(text) => Self::str(text),
            serde_json::Value::Array(items) => {
                Self::List(items.iter().map(Self::from_serde).collect())
            }
            // An integer past 64 bits stands in a document as a marker
            // (`json_utils::marker`): the serializers see the integer.
            serde_json::Value::Object(map) => {
                match super::marker::seen()
                    .then(|| super::marker::int_of(map))
                    .flatten()
                {
                    Some(int) => Self::Int(int),
                    None => Self::Dict(
                        map.iter()
                            .map(|(key, value)| (Key::str(key), Self::from_serde(value)))
                            .collect(),
                    ),
                }
            }
        })
    }
}

fn key_text_lossy(key: &Key) -> String {
    match key {
        Key::Str(text) => text.to_string_lossy().into_owned(),
        Key::Int(int) => int.to_string(),
        Key::Float(value) => super::encode::float_text(*value),
        Key::Bool(true) => "true".to_string(),
        Key::Bool(false) => "false".to_string(),
        Key::None => "null".to_string(),
        Key::Complex(real, imag) => format!(
            "({}{}{}j)",
            python_float_repr(*real),
            if imag.is_sign_negative() { "" } else { "+" },
            python_float_repr(*imag)
        ),
        Key::Bytes(bytes) => format!("{bytes:?}"),
        Key::Ellipsis => "Ellipsis".to_string(),
        Key::Tuple(items) => format!(
            "({})",
            items
                .iter()
                .map(key_text_lossy)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

enum RealRef<'a> {
    Bool(bool),
    Int(&'a Int),
    Float(f64),
}

fn reals_equal(left: &RealRef<'_>, right: &RealRef<'_>) -> bool {
    let as_int = |real: &RealRef<'_>| -> Option<Int> {
        match real {
            RealRef::Bool(value) => Some(Int::Small(i64::from(*value))),
            RealRef::Int(int) => Some((*int).clone()),
            RealRef::Float(_) => None,
        }
    };
    match (left, right) {
        (RealRef::Float(a), RealRef::Float(b)) => a == b,
        (RealRef::Float(a), other) | (other, RealRef::Float(a)) => {
            as_int(other).is_some_and(|int| int.equals_f64(*a))
        }
        _ => as_int(left) == as_int(right),
    }
}

/// An item of a container against another: the identity shortcut first,
/// which for the shared `NaN` makes it equal to itself.
fn items_equal(left: &Value, right: &Value) -> bool {
    crate::exec::stack::deep(|| match (left, right) {
        (Value::Float(a), Value::Float(b)) if a.is_nan() && b.is_nan() => true,
        _ => left == right,
    })
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        if let (Some(left), Some(right)) = (self.real(), other.real()) {
            return reals_equal(&left, &right);
        }
        match (self, other) {
            (Self::None, Self::None) => true,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::List(left), Self::List(right)) => {
                left.len() == right.len() && left.iter().zip(right).all(|(a, b)| items_equal(a, b))
            }
            (Self::Dict(left), Self::Dict(right)) => {
                left.len() == right.len()
                    && left.iter().all(|(key, value)| {
                        right
                            .get(key)
                            .is_some_and(|other| items_equal(value, other))
                    })
            }
            _ => false,
        }
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::str(text)
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        crate::exec::stack::deep(|| match self {
            Self::None => Self::None,
            Self::Bool(flag) => Self::Bool(*flag),
            Self::Int(int) => Self::Int(int.clone()),
            Self::Float(value) => Self::Float(*value),
            Self::Str(text) => Self::Str(text.clone()),
            Self::List(items) => Self::List(items.clone()),
            Self::Dict(dict) => Self::Dict(dict.clone()),
        })
    }
}

impl Value {
    /// The dict this value is, taken out of it, or the value itself.
    pub fn into_dict(mut self) -> Result<Dict, Value> {
        match &mut self {
            Self::Dict(dict) => Ok(std::mem::take(dict)),
            _ => Err(self),
        }
    }

    /// The list this value is, taken out of it, or the value itself.
    pub fn into_list(mut self) -> Result<Vec<Value>, Value> {
        match &mut self {
            Self::List(items) => Ok(std::mem::take(items)),
            _ => Err(self),
        }
    }

    /// A container that holds a container: the only kind whose drop would
    /// recurse.
    fn nests(&self) -> bool {
        match self {
            Self::List(items) => items.iter().any(Self::is_container),
            Self::Dict(dict) => dict.values().any(Self::is_container),
            _ => false,
        }
    }

    fn is_container(&self) -> bool {
        match self {
            Self::List(items) => !items.is_empty(),
            Self::Dict(dict) => !dict.is_empty(),
            _ => false,
        }
    }

    /// Move the containers under `self` onto `pending`, leaving `None` in
    /// their place.
    fn take_nested(&mut self, pending: &mut Vec<Value>) {
        let children: &mut dyn Iterator<Item = &mut Value> = match self {
            Self::List(items) => &mut items.iter_mut(),
            Self::Dict(dict) => &mut dict.values_mut(),
            _ => return,
        };
        for child in children {
            if child.is_container() {
                pending.push(std::mem::replace(child, Self::None));
            }
        }
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        // A flat container (the common value) drops as it is; a nested one
        // is emptied level by level, so no drop goes deeper than one level.
        if !self.nests() {
            return;
        }
        let mut pending = Vec::new();
        self.take_nested(&mut pending);
        while let Some(mut value) = pending.pop() {
            value.take_nested(&mut pending);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_keys_collide_as_in_python() {
        let mut dict = Dict::new();
        dict.insert(Key::Int(Int::Small(1)), Value::str("a"));
        dict.insert(Key::Bool(true), Value::str("b"));
        dict.insert(Key::Float(1.0), Value::str("c"));
        dict.insert(Key::Complex(1.0, 0.0), Value::str("d"));
        assert_eq!(dict.len(), 1);
        assert!(matches!(dict.keys().next(), Some(Key::Int(_))));
        assert_eq!(dict.values().next(), Some(&Value::str("d")));
        assert_ne!(Key::Float(0.5), Key::Int(Int::Small(0)));
        assert_eq!(Key::Float(-0.0), Key::Int(Int::Small(0)));
    }

    #[test]
    fn values_compare_as_python_compares() {
        assert_eq!(Value::int(1), Value::Float(1.0));
        assert_eq!(Value::Bool(false), Value::int(0));
        assert_ne!(Value::Float(f64::NAN), Value::Float(f64::NAN));
        assert_eq!(
            Value::List(vec![Value::Float(f64::NAN)]),
            Value::List(vec![Value::Float(f64::NAN)])
        );
        assert_ne!(Value::str("1"), Value::int(1));
        let mut left = Dict::new();
        left.insert(Key::str("a"), Value::int(1));
        left.insert(Key::str("b"), Value::int(2));
        let mut right = Dict::new();
        right.insert(Key::str("b"), Value::Float(2.0));
        right.insert(Key::str("a"), Value::int(1));
        assert_eq!(Value::Dict(left), Value::Dict(right));
    }

    #[test]
    fn the_lossy_form_is_plain_json() {
        let mut text = PyStr::from("x");
        text.push(0xD83D);
        let value = Value::List(vec![Value::Str(text), Value::Float(f64::NAN)]);
        assert_eq!(
            value.to_serde_lossy(),
            serde_json::json!(["x\u{FFFD}", null])
        );
    }
}
