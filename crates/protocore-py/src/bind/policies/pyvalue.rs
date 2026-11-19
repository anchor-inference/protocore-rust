// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A Python object as the value `json.dumps` reads it.
//!
//! The reading the loop guard's fingerprint asks of a call's arguments:
//! `str`, `None`, `bool`, `int`, `float`, `list` or `tuple` and `dict` (keys
//! `str`, `int`, `float`, `bool` or `None`); anything else is the `TypeError`
//! the reference's encoder raises. Lone surrogates in a text survive, and an
//! integer is as large as Python makes it.

use protocore::json_utils::{Dict, Int, Key, PyStr, Value};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};

/// The text of a Python `str`, lone surrogates included.
pub(super) fn text_of(text: &Bound<'_, PyString>) -> PyResult<PyStr> {
    if let Ok(plain) = text.to_str() {
        return Ok(PyStr::from(plain));
    }
    let encoded = text.call_method1("encode", ("utf-8", "surrogatepass"))?;
    let bytes = encoded.cast::<PyBytes>()?.as_bytes().to_vec();
    PyStr::from_generalized_utf8(bytes)
        .map_err(|_| PyValueError::new_err("text is not well-formed after surrogatepass"))
}

fn int_of(object: &Bound<'_, PyAny>) -> PyResult<Int> {
    if let Ok(small) = object.extract::<i64>() {
        return Ok(Int::Small(small));
    }
    let negative = object.lt(0)?;
    let magnitude = if negative {
        object.neg()?
    } else {
        object.clone()
    };
    let bits: usize = magnitude.call_method0("bit_length")?.extract()?;
    let length = bits.div_ceil(8);
    let bytes: Vec<u8> = magnitude
        .call_method1("to_bytes", (length, "big"))?
        .cast::<PyBytes>()?
        .as_bytes()
        .to_vec();
    let digits: Vec<u8> = bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0F])
        .collect();
    Ok(Int::from_radix(&digits, 16, negative))
}

fn key_of(key: &Bound<'_, PyAny>) -> PyResult<Key> {
    if let Ok(text) = key.cast::<PyString>() {
        return Ok(Key::Str(text_of(text)?));
    }
    if key.is_none() {
        return Ok(Key::None);
    }
    if let Ok(flag) = key.cast::<PyBool>() {
        return Ok(Key::Bool(flag.is_true()));
    }
    if key.is_instance_of::<PyInt>() {
        return int_of(key).map(Key::Int);
    }
    if let Ok(float) = key.cast::<PyFloat>() {
        return Ok(Key::Float(float.value()));
    }
    Err(PyTypeError::new_err(format!(
        "keys must be str, int, float, bool or None, not {}",
        key.get_type().name()?
    )))
}

/// The value of `object`, as `json.dumps` reads it.
pub(super) fn value_of(object: &Bound<'_, PyAny>) -> PyResult<Value> {
    crate::rt::depth::level(object.py(), c" while encoding a JSON object", || {
        if let Ok(text) = object.cast::<PyString>() {
            return Ok(Value::Str(text_of(text)?));
        }
        if object.is_none() {
            return Ok(Value::None);
        }
        if let Ok(flag) = object.cast::<PyBool>() {
            return Ok(Value::Bool(flag.is_true()));
        }
        if object.is_instance_of::<PyInt>() {
            return int_of(object).map(Value::Int);
        }
        if let Ok(float) = object.cast::<PyFloat>() {
            return Ok(Value::Float(float.value()));
        }
        if object.is_instance_of::<PyList>() || object.is_instance_of::<PyTuple>() {
            return object
                .try_iter()?
                .map(|item| value_of(&item?))
                .collect::<PyResult<Vec<_>>>()
                .map(Value::List);
        }
        if let Ok(dict) = object.cast::<PyDict>() {
            let mut out = Dict::new();
            for (key, item) in dict.iter() {
                out.insert(key_of(&key)?, value_of(&item)?);
            }
            return Ok(Value::Dict(out));
        }
        Err(PyTypeError::new_err(format!(
            "Object of type {} is not JSON serializable",
            object.get_type().name()?
        )))
    })
}
