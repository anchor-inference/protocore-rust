// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An integer a JSON number of the Rust value cannot hold.
//!
//! The pin's `dict[str, Any]` fields (`Message.metadata`, a tool call's
//! arguments, ...) hold Python integers of any size, and its dumps, JSON text
//! and snapshots write them as they are. The crate's documents are
//! `serde_json::Value`s, whose numbers stop at 64 bits, so an integer past
//! them is written into the document as an object of one key, [`KEY`], whose
//! text is the integer's digits, and every conversion of a document out of the
//! crate - to Python objects ([`decode`]), to JSON text ([`Decoded`]) - writes
//! the integer again. Nothing else of the process pays for it: the first such
//! integer sets [`seen`], and until then every conversion is the one it was.

use std::sync::atomic::{AtomicBool, Ordering};

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyInt, PyList};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

/// The one key of the object that stands for an integer past 64 bits.
pub(crate) const KEY: &str = "$protocore.int";

static SEEN: AtomicBool = AtomicBool::new(false);

/// Whether any document of this process holds such an integer.
#[inline]
pub(crate) fn seen() -> bool {
    SEEN.load(Ordering::Relaxed)
}

/// The document's stand-in for the integer `int` (a Python `int` past what
/// `i64` and `u64` hold).
pub(crate) fn stand_in(int: &Bound<'_, PyAny>) -> PyResult<Value> {
    let digits = int.str()?.to_string();
    SEEN.store(true, Ordering::Relaxed);
    let mut map = Map::with_capacity(1);
    map.insert(KEY.to_owned(), Value::String(digits));
    Ok(Value::Object(map))
}

/// The digits of an object that stands for an integer, or `None`.
pub(crate) fn digits(map: &Map<String, Value>) -> Option<&str> {
    if map.len() != 1 {
        return None;
    }
    match map.get(KEY) {
        Some(Value::String(digits)) => Some(digits),
        _ => None,
    }
}

/// The Python integer that `digits` write.
pub(crate) fn to_int<'py>(py: Python<'py>, digits: &str) -> PyResult<Bound<'py, PyAny>> {
    Ok(py
        .get_type::<PyInt>()
        .call1((digits,))?
        .into_any())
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
                && let Some(Ok(text)) = entries.get_item(KEY)?.map(|t| t.extract::<String>())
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
                if let Some(digits) = digits(map) {
                    let raw = serde_json::value::RawValue::from_string(digits.to_owned())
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
