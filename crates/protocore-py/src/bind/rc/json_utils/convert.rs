// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Between the crate's values and Python's: text with lone surrogates,
//! integers of any size, keys of any hashable literal kind; the parsers'
//! exceptions with the cause the reference chains; the interpreter host.

use std::sync::OnceLock;

use pyo3::exceptions::{
    PyOverflowError, PyRecursionError, PySyntaxError, PyTypeError, PyValueError,
};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBool, PyBytes, PyComplex, PyDict, PyFloat, PyList, PyString, PyTuple};

use protocore::json_utils::host::PythonHost;
use protocore::json_utils::literal::LiteralErrorKind;
use protocore::json_utils::{Cause, Int, Key, ParseError, PyStr, Value};

use crate::rt::gil::py_enter;

/// The facade module whose exception classes the parsers raise.
const MODULE: &str = "protocore.json_utils";

static OUTPUT_PARSER_EXCEPTION: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static NESTING_DEPTH_EXCEEDED: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static JSON_DECODE_ERROR: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static JSON_NAN: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// An attribute of a module (a class of the facade module, which imports
/// this extension, so it is read on first use rather than at load time).
fn facade_class<'py>(
    py: Python<'py>,
    cell: &'static PyOnceLock<Py<PyAny>>,
    module: &str,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let class = cell.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        Ok(py.import(module)?.getattr(name)?.unbind())
    })?;
    Ok(class.bind(py).clone())
}

pub(super) fn output_parser_exception(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    facade_class(
        py,
        &OUTPUT_PARSER_EXCEPTION,
        MODULE,
        "OutputParserException",
    )
}

// --- text ------------------------------------------------------------------------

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

/// The text of an argument that must be a `str`.
pub(super) fn text_arg(value: &Bound<'_, PyAny>, what: &str) -> PyResult<PyStr> {
    match value.cast::<PyString>() {
        Ok(text) => text_of(text),
        Err(_) => Err(PyTypeError::new_err(format!(
            "{what} must be str, not {}",
            value.get_type().name()?
        ))),
    }
}

/// A Python `str` of the text.
pub(super) fn py_text<'py>(py: Python<'py>, text: &PyStr) -> PyResult<Bound<'py, PyAny>> {
    if let Some(plain) = text.as_str() {
        return Ok(PyString::new(py, plain).into_any());
    }
    PyBytes::new(py, text.as_bytes()).call_method1("decode", ("utf-8", "surrogatepass"))
}

// --- values ------------------------------------------------------------------------

/// Enter one level of a recursive walk the way a C extension does, so a
/// deep value is Python's `RecursionError`, not a native stack overflow.
pub(super) struct Recursion;

impl Recursion {
    pub(super) fn enter(py: Python<'_>, where_: &'static std::ffi::CStr) -> PyResult<Self> {
        // SAFETY: the GIL is held (the token proves it); the call only
        // counts the depth and sets RecursionError past the limit.
        if unsafe { ffi::Py_EnterRecursiveCall(where_.as_ptr()) } != 0 {
            return Err(PyErr::fetch(py));
        }
        Ok(Self)
    }
}

impl Drop for Recursion {
    fn drop(&mut self) {
        // SAFETY: paired with the successful enter above, GIL still held.
        unsafe { ffi::Py_LeaveRecursiveCall() };
    }
}

fn py_int<'py>(py: Python<'py>, int: &Int) -> PyResult<Bound<'py, PyAny>> {
    if let Some(small) = int.as_i64() {
        return Ok(small.into_pyobject(py)?.into_any());
    }
    let magnitude = py.get_type::<pyo3::types::PyInt>().call_method1(
        "from_bytes",
        (PyBytes::new(py, &int.magnitude_le_bytes()), "little"),
    )?;
    if int.is_negative() {
        magnitude.neg()
    } else {
        Ok(magnitude)
    }
}

pub(super) fn py_key<'py>(py: Python<'py>, key: &Key) -> PyResult<Bound<'py, PyAny>> {
    Ok(match key {
        Key::None => py.None().into_bound(py),
        Key::Bool(flag) => PyBool::new(py, *flag).to_owned().into_any(),
        Key::Int(int) => py_int(py, int)?,
        Key::Float(value) => PyFloat::new(py, *value).into_any(),
        Key::Complex(real, imag) => PyComplex::from_doubles(py, *real, *imag).into_any(),
        Key::Str(text) => py_text(py, text)?,
        Key::Bytes(bytes) => PyBytes::new(py, bytes).into_any(),
        Key::Ellipsis => py.Ellipsis().into_bound(py),
        Key::Tuple(items) => {
            let items = items
                .iter()
                .map(|item| py_key(py, item))
                .collect::<PyResult<Vec<_>>>()?;
            PyTuple::new(py, items)?.into_any()
        }
    })
}

/// A float as `json.loads` returns it: `NaN` is the one object
/// `json.decoder.NaN`, so a container holding it equals another that does.
fn py_float(py: Python<'_>, value: f64) -> PyResult<Bound<'_, PyAny>> {
    if value.is_nan() {
        return facade_class(py, &JSON_NAN, "json.decoder", "NaN");
    }
    Ok(PyFloat::new(py, value).into_any())
}

/// The Python object of a parsed value.
pub(crate) fn py_value<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::None => py.None().into_bound(py),
        Value::Bool(flag) => PyBool::new(py, *flag).to_owned().into_any(),
        Value::Int(int) => py_int(py, int)?,
        Value::Float(value) => py_float(py, *value)?,
        Value::Str(text) => py_text(py, text)?,
        Value::List(items) => {
            let _level = Recursion::enter(py, c" while converting a JSON array")?;
            let list = PyList::empty(py);
            for item in items {
                list.append(py_value(py, item)?)?;
            }
            list.into_any()
        }
        Value::Dict(dict) => {
            let _level = Recursion::enter(py, c" while converting a JSON object")?;
            let out = PyDict::new(py);
            for (key, item) in dict {
                out.set_item(py_key(py, key)?, py_value(py, item)?)?;
            }
            out.into_any()
        }
    })
}

/// The value of a Python object, as `json.dumps` reads it: `str`, `None`,
/// `bool`, `int`, `float`, `list` or `tuple`, `dict` (keys `str`, `int`,
/// `float`, `bool` or `None`); anything else is the `TypeError` it raises.
pub(super) fn value_of(object: &Bound<'_, PyAny>) -> PyResult<Value> {
    let py = object.py();
    if let Ok(text) = object.cast::<PyString>() {
        return Ok(Value::Str(text_of(text)?));
    }
    if object.is_none() {
        return Ok(Value::None);
    }
    if let Ok(flag) = object.cast::<PyBool>() {
        return Ok(Value::Bool(flag.is_true()));
    }
    if object.is_instance_of::<pyo3::types::PyInt>() {
        return int_of(object).map(Value::Int);
    }
    if let Ok(float) = object.cast::<PyFloat>() {
        return Ok(Value::Float(float.value()));
    }
    if object.is_instance_of::<PyList>() || object.is_instance_of::<PyTuple>() {
        let _level = Recursion::enter(py, c" while encoding a JSON object")?;
        return object
            .try_iter()?
            .map(|item| value_of(&item?))
            .collect::<PyResult<Vec<_>>>()
            .map(Value::List);
    }
    if let Ok(dict) = object.cast::<PyDict>() {
        let _level = Recursion::enter(py, c" while encoding a JSON object")?;
        let mut out = protocore::json_utils::Dict::new();
        for (key, item) in dict.iter() {
            out.insert(key_of(&key)?, value_of(&item)?);
        }
        return Ok(Value::Dict(out));
    }
    Err(PyTypeError::new_err(format!(
        "Object of type {} is not JSON serializable",
        object.get_type().name()?
    )))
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
    if key.is_instance_of::<pyo3::types::PyInt>() {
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

// --- exceptions --------------------------------------------------------------------

/// The Python exception of a parser's refusal, chained as the reference
/// chains it.
pub(super) fn py_error(py: Python<'_>, error: ParseError) -> PyErr {
    match build_error(py, error) {
        Ok(err) | Err(err) => err,
    }
}

fn build_error(py: Python<'_>, error: ParseError) -> PyResult<PyErr> {
    Ok(match error {
        ParseError::OutputParser { message, cause } => {
            let exc = output_parser_exception(py)?.call1((message,))?;
            match cause {
                Cause::None => {}
                Cause::Suppressed => exc.setattr("__suppress_context__", true)?,
                Cause::Decode { error, doc } => {
                    let decode_error =
                        facade_class(py, &JSON_DECODE_ERROR, "json", "JSONDecodeError")?
                            .call1((error.msg, py_text(py, &doc)?, error.pos))?;
                    exc.setattr("__cause__", decode_error)?;
                }
                Cause::Literal(refusal) => {
                    let cause = match refusal.kind {
                        LiteralErrorKind::Syntax => PySyntaxError::new_err(refusal.message),
                        LiteralErrorKind::Type => PyTypeError::new_err(refusal.message),
                        LiteralErrorKind::Value | LiteralErrorKind::Overflow => {
                            PyValueError::new_err(refusal.message)
                        }
                    };
                    exc.setattr("__cause__", cause.value(py))?;
                }
            }
            PyErr::from_value(exc)
        }
        ParseError::NestingDepth(message) => PyErr::from_value(
            facade_class(
                py,
                &NESTING_DEPTH_EXCEEDED,
                MODULE,
                "JSONNestingDepthExceeded",
            )?
            .call1((message,))?,
        ),
        ParseError::Value(message) => PyValueError::new_err(message),
        ParseError::Type(message) => PyTypeError::new_err(message),
        ParseError::Overflow(message) => PyOverflowError::new_err(message),
        ParseError::Recursion(message) => PyRecursionError::new_err(message),
    })
}

// --- the interpreter host ------------------------------------------------------------

/// `sys.version_info.minor`, read once at load.
static PYTHON_MINOR: OnceLock<u32> = OnceLock::new();

pub(super) fn record_python_minor(py: Python<'_>) -> PyResult<()> {
    let minor: u32 = py
        .import("sys")?
        .getattr("version_info")?
        .getattr("minor")?
        .extract()?;
    let _ = PYTHON_MINOR.set(minor);
    Ok(())
}

/// The running interpreter, asked from inside a call from Python (the GIL
/// is held, no native lock is).
pub(super) struct InterpreterHost;

pub(super) static INTERPRETER: InterpreterHost = InterpreterHost;

impl PythonHost for InterpreterHost {
    fn python_minor(&self) -> u32 {
        PYTHON_MINOR
            .get()
            .copied()
            .unwrap_or(protocore::json_utils::host::DEFAULT_PYTHON_MINOR)
    }

    fn int_max_str_digits(&self) -> usize {
        py_enter(|py| {
            py.import("sys")
                .and_then(|sys| sys.call_method0("get_int_max_str_digits"))
                .and_then(|limit| limit.extract::<usize>())
                .unwrap_or(protocore::json_utils::host::DEFAULT_INT_MAX_STR_DIGITS)
        })
    }

    fn syntax_warning(&self, message: &str, lineno: usize) -> bool {
        py_enter(|py| {
            let warned = py.import("warnings").and_then(|warnings| {
                warnings.call_method1(
                    "warn_explicit",
                    (
                        message,
                        py.get_type::<pyo3::exceptions::PySyntaxWarning>(),
                        "<unknown>",
                        lineno,
                    ),
                )
            });
            warned.is_ok()
        })
    }

    fn unicode_name(&self, name: &str) -> Option<u32> {
        py_enter(|py| {
            let found = py
                .import("unicodedata")
                .and_then(|data| data.call_method1("lookup", (name,)))
                .ok()?;
            let found: String = found.extract().ok()?;
            let mut chars = found.chars();
            match (chars.next(), chars.next()) {
                (Some(only), None) => Some(u32::from(only)),
                _ => None,
            }
        })
    }

    fn identifier(&self, name: &str) -> Option<String> {
        py_enter(|py| {
            let text = PyString::new(py, name);
            if !text.call_method0("isidentifier").ok()?.is_truthy().ok()? {
                return None;
            }
            py.import("unicodedata")
                .and_then(|data| data.call_method1("normalize", ("NFKC", text)))
                .and_then(|normal| normal.extract::<String>())
                .ok()
        })
    }
}

/// Run `f` with the interpreter answering for the parsers.
pub(super) fn with_interpreter<R>(f: impl FnOnce() -> R) -> R {
    protocore::json_utils::host::with_host(&INTERPRETER, f)
}
