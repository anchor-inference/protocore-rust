// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `json.dumps` of CPython 3.14 for the values the parsers produce: the
//! default separators (`", "`, `": "`), or `","` and an indented layout with
//! `indent`; `\uXXXX` escapes with `ensure_ascii` (a pair for a character
//! outside the basic plane, a lone surrogate as itself); floats as
//! `float.__repr__` writes them with `NaN` / `Infinity` spelled out; a key
//! that is an `int`, `float`, `bool` or `None` written as text, any other
//! kind of key the `TypeError` `json.dumps` raises; `sort_keys` and
//! `separators` as `json.dumps` takes them (the form a digest is built from).

use std::fmt;

use super::bigint::Int;
use super::host;
use super::pystr::{CodePoints, PyStr};
use super::value::{Dict, Key, Value};
use crate::contracts::config::python_float_repr;

/// How [`dumps`] lays a value out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DumpOptions {
    /// Escape every non-ASCII character (`ensure_ascii`).
    pub ensure_ascii: bool,
    /// Spaces per level; `None` writes one line.
    pub indent: Option<usize>,
    /// `sort_keys=True`: the members of a dict in the order of their keys.
    /// `str` keys sort by code point and real-number keys (`bool`, `int`,
    /// `float`) by value; keys of both groups in one dict are the `TypeError`
    /// `sorted` raises.
    pub sort_keys: bool,
    /// `separators=(item, key)`; `None` is the default of `json.dumps` for
    /// the indent (`", "` on one line, `","` with an indent, and `": "`).
    pub separators: Option<(&'static str, &'static str)>,
}

impl Default for DumpOptions {
    /// `json.dumps(value)`.
    fn default() -> Self {
        Self {
            ensure_ascii: true,
            indent: None,
            sort_keys: false,
            separators: None,
        }
    }
}

impl DumpOptions {
    /// `separators=(",", ":")`: no padding, the form a fingerprint is built
    /// from.
    pub const fn compact() -> Self {
        Self {
            ensure_ascii: true,
            indent: None,
            sort_keys: false,
            separators: Some((",", ":")),
        }
    }

    /// `sort_keys=True`.
    pub const fn sorted(mut self) -> Self {
        self.sort_keys = true;
        self
    }

    /// `ensure_ascii=False`.
    pub const fn utf8(mut self) -> Self {
        self.ensure_ascii = false;
        self
    }

    fn item_separator(&self) -> &'static str {
        match self.separators {
            Some((item, _)) => item,
            None if self.indent.is_some() => ",",
            None => ", ",
        }
    }

    fn key_separator(&self) -> &'static str {
        self.separators.map_or(": ", |(_, key)| key)
    }
}

/// `sorted(dict.items())` of the C encoder: by key, which never ties.
fn sorted_items(dict: &Dict) -> Result<Vec<(&Key, &Value)>, EncodeError> {
    let mut items: Vec<(&Key, &Value)> = dict.iter().collect();
    let all_str = items.iter().all(|(key, _)| key.as_pystr().is_some());
    if all_str {
        items.sort_by(|(left, _), (right, _)| {
            let left = left.as_pystr().map_or(&[][..], PyStr::as_bytes);
            let right = right.as_pystr().map_or(&[][..], PyStr::as_bytes);
            // UTF-8 (surrogates included) orders bytes as code points.
            left.cmp(right)
        });
        return Ok(items);
    }
    let real = |key: &Key| -> Option<f64> {
        match key {
            Key::Bool(value) => Some(f64::from(u8::from(*value))),
            Key::Int(int) => int.to_f64(),
            Key::Float(value) => Some(*value),
            _ => None,
        }
    };
    if let Some(bad) = items.iter().find(|(key, _)| real(key).is_none()) {
        let other = items
            .iter()
            .find(|(key, _)| key.type_name() != bad.0.type_name())
            .map_or(bad.0.type_name(), |(key, _)| key.type_name());
        return Err(EncodeError::Type(format!(
            "'<' not supported between instances of '{}' and '{}'",
            bad.0.type_name(),
            other
        )));
    }
    items.sort_by(|(left, _), (right, _)| {
        let (left, right) = (
            real(left).unwrap_or(f64::NAN),
            real(right).unwrap_or(f64::NAN),
        );
        left.partial_cmp(&right)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(items)
}

/// Why `json.dumps` raised.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// `TypeError`: a key of a kind JSON has no text for.
    Type(String),
    /// `ValueError`: an integer past the digit limit.
    Value(String),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Type(message) | Self::Value(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for EncodeError {}

/// A float as `json.dumps` writes it.
pub fn float_text(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value.is_infinite() {
        if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
    } else {
        python_float_repr(value)
    }
}

/// `str(n)`, under the digit limit.
pub fn int_text(int: &Int) -> Result<String, EncodeError> {
    let digits = int.decimal_digits();
    if let Some(limit) = host::digit_limit_exceeded(digits.len()) {
        return Err(EncodeError::Value(format!(
            "Exceeds the limit ({limit} digits) for integer string conversion; use \
             sys.set_int_max_str_digits() to increase the limit"
        )));
    }
    Ok(if int.is_negative() {
        format!("-{digits}")
    } else {
        digits
    })
}

/// Write `text` as a JSON string.
pub fn write_string(out: &mut String, text: &[u8], ensure_ascii: bool) {
    out.push('"');
    for (_, cp) in CodePoints::new(text) {
        match cp {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x0A => out.push_str("\\n"),
            0x0D => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0C => out.push_str("\\f"),
            0..=0x1F => out.push_str(&format!("\\u{cp:04x}")),
            0x7F.. if ensure_ascii => {
                if cp >= 0x1_0000 {
                    let offset = cp - 0x1_0000;
                    let high = 0xD800 | (offset >> 10);
                    let low = 0xDC00 | (offset & 0x3FF);
                    out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                } else {
                    out.push_str(&format!("\\u{cp:04x}"));
                }
            }
            _ => match char::from_u32(cp) {
                Some(ch) => out.push(ch),
                // A lone surrogate without `ensure_ascii`: the result is a
                // Python `str` that holds it; as UTF-8 it reads as U+FFFD.
                None => out.push('\u{FFFD}'),
            },
        }
    }
    out.push('"');
}

fn key_text(key: &Key) -> Result<Option<String>, EncodeError> {
    Ok(match key {
        Key::Str(_) => None,
        Key::Float(value) => Some(float_text(*value)),
        Key::Bool(true) => Some("true".to_string()),
        Key::Bool(false) => Some("false".to_string()),
        Key::None => Some("null".to_string()),
        Key::Int(int) => Some(int_text(int)?),
        other => {
            return Err(EncodeError::Type(format!(
                "keys must be str, int, float, bool or None, not {}",
                other.type_name()
            )));
        }
    })
}

struct Writer {
    out: String,
    options: DumpOptions,
}

impl Writer {
    fn newline(&mut self, level: usize) {
        if let Some(width) = self.options.indent {
            self.out.push('\n');
            self.out.push_str(&" ".repeat(width * level));
        }
    }

    fn item_separator(&mut self) {
        self.out.push_str(self.options.item_separator());
    }

    fn value(&mut self, value: &Value, level: usize) -> Result<(), EncodeError> {
        crate::exec::stack::deep(|| {
            match value {
                Value::None => self.out.push_str("null"),
                Value::Bool(true) => self.out.push_str("true"),
                Value::Bool(false) => self.out.push_str("false"),
                Value::Int(int) => {
                    let text = int_text(int)?;
                    self.out.push_str(&text);
                }
                Value::Float(float) => self.out.push_str(&float_text(*float)),
                Value::Str(text) => {
                    write_string(&mut self.out, text.as_bytes(), self.options.ensure_ascii)
                }
                Value::List(items) => {
                    if items.is_empty() {
                        self.out.push_str("[]");
                        return Ok(());
                    }
                    self.out.push('[');
                    for (index, item) in items.iter().enumerate() {
                        if index > 0 {
                            self.item_separator();
                        }
                        self.newline(level + 1);
                        self.value(item, level + 1)?;
                    }
                    self.newline(level);
                    self.out.push(']');
                }
                Value::Dict(dict) => {
                    if dict.is_empty() {
                        self.out.push_str("{}");
                        return Ok(());
                    }
                    self.out.push('{');
                    let items: Vec<(&Key, &Value)> = if self.options.sort_keys {
                        sorted_items(dict)?
                    } else {
                        dict.iter().collect()
                    };
                    for (index, (key, item)) in items.into_iter().enumerate() {
                        if index > 0 {
                            self.item_separator();
                        }
                        self.newline(level + 1);
                        match key_text(key)? {
                            Some(text) => write_string(
                                &mut self.out,
                                text.as_bytes(),
                                self.options.ensure_ascii,
                            ),
                            None => {
                                let text = key.as_pystr().map_or(&[][..], PyStr::as_bytes);
                                write_string(&mut self.out, text, self.options.ensure_ascii);
                            }
                        }
                        self.out.push_str(self.options.key_separator());
                        self.value(item, level + 1)?;
                    }
                    self.newline(level);
                    self.out.push('}');
                }
            }
            Ok(())
        })
    }
}

/// `json.dumps(value, ensure_ascii=..., indent=..., sort_keys=...,
/// separators=...)`.
pub fn dumps(value: &Value, options: DumpOptions) -> Result<String, EncodeError> {
    let mut writer = Writer {
        out: String::new(),
        options,
    };
    writer.value(value, 0)?;
    Ok(writer.out)
}

/// `json.dumps` of a value serde holds: string keys only and integers in
/// 64 bits, so neither error of [`dumps`] can arise.
pub fn dumps_serde(value: &serde_json::Value, options: DumpOptions) -> String {
    match dumps(&Value::from_serde(value), options) {
        Ok(text) => text,
        // Unreachable for a serde value; the text of the error rather than a
        // panic keeps a digest computable if the invariant ever moved.
        Err(error) => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_utils::value::Dict;

    #[test]
    fn the_default_layout_matches_json_dumps() {
        let mut dict = Dict::new();
        dict.insert(
            Key::str("a"),
            Value::List(vec![Value::int(1), Value::Float(1e16)]),
        );
        dict.insert(Key::Int(Int::Small(2)), Value::str("é\u{1F600}\"\u{7f}"));
        dict.insert(Key::Float(0.5), Value::Float(f64::NEG_INFINITY));
        dict.insert(Key::Bool(true), Value::None);
        assert_eq!(
            dumps(&Value::Dict(dict), DumpOptions::default()).expect("encodes"),
            "{\"a\": [1, 1e+16], \"2\": \"\\u00e9\\ud83d\\ude00\\\"\\u007f\", \"0.5\": -Infinity, \"true\": null}"
        );
    }

    #[test]
    fn indent_writes_one_member_per_line() {
        let mut dict = Dict::new();
        dict.insert(
            Key::str("a"),
            Value::List(vec![Value::int(1), Value::List(vec![])]),
        );
        dict.insert(Key::str("b"), Value::Dict(Dict::new()));
        let options = DumpOptions {
            indent: Some(2),
            ..DumpOptions::default()
        };
        assert_eq!(
            dumps(&Value::Dict(dict), options).expect("encodes"),
            "{\n  \"a\": [\n    1,\n    []\n  ],\n  \"b\": {}\n}"
        );
    }

    #[test]
    fn sorted_compact_is_the_fingerprint_form() {
        let mut dict = Dict::new();
        dict.insert(Key::str("b"), Value::Float(1e-5));
        dict.insert(Key::str("a"), Value::str("é"));
        dict.insert(Key::str("\u{e9}"), Value::int(1));
        assert_eq!(
            dumps(&Value::Dict(dict.clone()), DumpOptions::compact().sorted()).expect("encodes"),
            "{\"a\":\"\\u00e9\",\"b\":1e-05,\"\\u00e9\":1}"
        );
        assert_eq!(
            dumps(&Value::Dict(dict), DumpOptions::compact().sorted().utf8()).expect("encodes"),
            "{\"a\":\"é\",\"b\":1e-05,\"é\":1}"
        );
    }

    #[test]
    fn sorting_a_str_and_an_int_key_is_a_type_error() {
        let mut dict = Dict::new();
        dict.insert(Key::str("a"), Value::None);
        dict.insert(Key::Int(Int::Small(1)), Value::None);
        assert!(matches!(
            dumps(&Value::Dict(dict), DumpOptions::default().sorted()),
            Err(EncodeError::Type(_))
        ));
    }

    #[test]
    fn a_tuple_key_is_the_type_error_of_json_dumps() {
        let mut dict = Dict::new();
        dict.insert(Key::Tuple(vec![]), Value::None);
        assert_eq!(
            dumps(&Value::Dict(dict), DumpOptions::default()),
            Err(EncodeError::Type(
                "keys must be str, int, float, bool or None, not tuple".to_string()
            ))
        );
    }
}
