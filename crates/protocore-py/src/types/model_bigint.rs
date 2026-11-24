// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An integer a JSON number of the Rust value cannot hold.
//!
//! The pin's `dict[str, Any]` fields (`Message.metadata`, a tool call's
//! arguments, ...) hold Python integers of any size, and its dumps, JSON text
//! and snapshots write them as they are. The crate's documents are
//! `serde_json::Value`s, whose numbers stop at 64 bits, so an integer past
//! them is written into the document as an object of one key, whose text is
//! the integer in hex (`protocore::json_utils::marker`: the key is made of a
//! random number of the process, so no dictionary of a host or a model has
//! it), and every conversion of a document out of the crate - to Python
//! objects ([`decode`]), to JSON text ([`Decoded`]), to the text of a digest
//! (the crate's own) - writes the integer again. The hex of an integer is
//! made and read without Python's limit on the digits of a decimal one.
//! Nothing else of the process pays for it: the first such integer sets
//! [`seen`], and until then every conversion is the one it was.

use protocore::json_utils::marker;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyInt, PyList, PyTuple};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

/// Whether any document of this process holds such an integer.
#[inline]
pub(crate) fn seen() -> bool {
    marker::seen()
}

/// The document's stand-in for the integer `int` (a Python `int` past what
/// `i64` and `u64` hold).
pub(crate) fn stand_in(int: &Bound<'_, PyAny>) -> PyResult<Value> {
    let hex: String = int.call_method1("__format__", ("x",))?.extract()?;
    marker::stand_in(&hex)
        .ok_or_else(|| pyo3::exceptions::PyValueError::new_err("an integer written in hex is not"))
}

/// The hex text of an object that stands for an integer, or `None`.
pub(crate) fn digits(map: &Map<String, Value>) -> Option<&str> {
    marker::hex_of(map)
}

/// The Python integer that `hex` writes.
pub(crate) fn to_int<'py>(py: Python<'py>, hex: &str) -> PyResult<Bound<'py, PyAny>> {
    Ok(py.get_type::<PyInt>().call1((hex, 16))?.into_any())
}

/// `object` (made from a document) with every stand-in replaced by the
/// integer it stands for, in place; `object` itself when it is one.
pub(crate) fn decode<'py>(
    py: Python<'py>,
    object: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    if !seen() {
        return Ok(object);
    }
    crate::rt::depth::level(py, c" while reading a document", || {
        if let Ok(entries) = object.cast::<PyDict>() {
            if entries.len() == 1
                && let Some(Ok(text)) = entries
                    .get_item(marker::key())?
                    .map(|t| t.extract::<String>())
                && marker::is_hex(&text)
            {
                return to_int(py, &text);
            }
            let mut changed = Vec::new();
            for (key, item) in entries.iter() {
                if item.is_instance_of::<PyDict>() || item.is_instance_of::<PyList>() {
                    let read = decode(py, item.clone())?;
                    if !read.is(&item) {
                        changed.push((key, read));
                    }
                }
            }
            for (key, read) in changed {
                entries.set_item(key, read)?;
            }
            return Ok(object);
        }
        if let Ok(items) = object.cast::<PyList>() {
            for index in 0..items.len() {
                let item = items.get_item(index)?;
                if item.is_instance_of::<PyDict>() || item.is_instance_of::<PyList>() {
                    let read = decode(py, item.clone())?;
                    if !read.is(&item) {
                        items.set_item(index, read)?;
                    }
                }
            }
        }
        Ok(object)
    })
}

/// A document written as JSON with its stand-ins written as the numbers they
/// stand for.
pub(crate) struct Decoded<'a>(pub(crate) &'a Value);

impl Serialize for Decoded<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(map) => {
                if let Some(int) = marker::int_of(map) {
                    let sign = if int.is_negative() { "-" } else { "" };
                    let raw = serde_json::value::RawValue::from_string(format!(
                        "{sign}{}",
                        int.decimal_digits()
                    ))
                    .map_err(serde::ser::Error::custom)?;
                    return raw.serialize(serializer);
                }
                let mut out = serializer.serialize_map(Some(map.len()))?;
                for (key, value) in map {
                    out.serialize_entry(key, &Decoded(value))?;
                }
                out.end()
            }
            Value::Array(items) => {
                let mut out = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    out.serialize_element(&Decoded(item))?;
                }
                out.end()
            }
            other => other.serialize(serializer),
        }
    }
}

/// Whether `text` holds a run of digits too long for 64 bits, where an
/// integer past them may be: JSON that carries one is read by Python's reader
/// (`pydantic_core` reads it as an integer, `serde_json` as a float).
pub(crate) fn may_hold(text: &str) -> bool {
    let mut run = 0usize;
    for byte in text.bytes() {
        if byte.is_ascii_digit() {
            run += 1;
            if run >= 19 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// `json.loads(text)` with an integer of any number of digits: Python's
/// reader refuses a run past `sys.get_int_max_str_digits()` (4300 by default),
/// which the pin's own reader (`pydantic_core`) does not, so the text is read
/// again with the integers made without the limit.
pub(crate) fn loads<'py>(py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyAny>> {
    let json = py.import("json")?;
    match json.call_method1("loads", (text,)) {
        Err(error)
            if error.is_instance_of::<PyValueError>(py)
                && error.value(py).to_string().starts_with("Exceeds the limit") =>
        {
            let parse = PyCFunction::new_closure(
                py,
                None,
                None,
                |args: &Bound<'_, PyTuple>, _: Option<&Bound<'_, PyDict>>| -> PyResult<Py<PyAny>> {
                    let py = args.py();
                    let text: String = args.get_item(0)?.extract()?;
                    let (negative, digits) = match text.strip_prefix('-') {
                        Some(rest) => (true, rest),
                        None => (false, text.as_str()),
                    };
                    let int = protocore::json_utils::Int::from_decimal(digits.as_bytes(), false);
                    let bytes = pyo3::types::PyBytes::new(py, &int.magnitude_le_bytes());
                    let made = py
                        .get_type::<PyInt>()
                        .call_method1("from_bytes", (bytes, "little"))?;
                    Ok(if negative {
                        made.call_method0("__neg__")?
                    } else {
                        made
                    }
                    .unbind())
                },
            )?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("parse_int", parse)?;
            json.call_method("loads", (text,), Some(&kwargs))
        }
        other => other,
    }
}

/// The place a JSON number of more than `limit` digits is refused as the
/// pin's reader (`jiter`) refuses it: `(line, column)` of the character after
/// the `limit + 1`-th digit of the first such integer, as it counts them.
pub(crate) fn out_of_range(text: &str, limit: usize) -> Option<(usize, usize)> {
    let (mut line, mut column) = (1usize, 0usize);
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        column += 1;
        if c == '\n' {
            line += 1;
            column = 0;
            continue;
        }
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_string = false,
                _ => {}
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == '-' || c.is_ascii_digit() {
            let mut digits = usize::from(c.is_ascii_digit());
            let mut integral = true;
            let mut consumed = 0usize;
            while let Some(&next) = chars.peek() {
                if next.is_ascii_digit() {
                    digits += 1;
                } else if matches!(next, '.' | 'e' | 'E' | '+' | '-') {
                    integral = false;
                } else {
                    break;
                }
                chars.next();
                consumed += 1;
                if integral && digits > limit {
                    // The error stands after the digit past the limit.
                    return Some((line, column + consumed + 1));
                }
            }
            column += consumed;
        }
    }
    None
}
