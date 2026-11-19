// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.json_utils`: the reference's defensive JSON layer, answered by
//! the crate's port (`protocore::json_utils`).
//!
//! The functions take and return Python's own values - text with lone
//! surrogates, integers of any size, `NaN`, dictionary keys of any literal
//! kind - and raise the reference's exceptions with the causes it chains.
//! Each call answers for the running interpreter (its version, digit limit,
//! warning filters, name database). The helpers that walk arbitrary Python
//! objects (`_json_diff`, `_normalise_literal`, `_coerce_generation_text`)
//! do so on the objects themselves, as the reference does.

mod classes;
pub(crate) mod convert;

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyFrozenSet, PyList, PySet, PyString, PyTuple};

use protocore::json_utils::parse::{AtomKind, JSON_WHITESPACE};
use protocore::json_utils::thinking::{
    JSON_FENCE_PATTERN, THINK_TAG_PATTERN, THINK_TAG_UNCLOSED_PATTERN,
    THINKING_PROCESS_PREFIX_PATTERN,
};
use protocore::json_utils::view::{
    ESC_BACKSLASH, ESC_HEX, ESC_NONE, HEX_DIGITS, SIMPLE_ESCAPES, ST_AFTER, ST_BEFORE, ST_DONE,
    ST_OBJ_COLON, ST_OBJ_KEY, ST_STRING, ST_TOKEN, ST_VALUE, SURROGATE_BASE, SURROGATE_HIGH_FIRST,
    SURROGATE_HIGH_LAST, SURROGATE_LOW_FIRST, SURROGATE_LOW_LAST, SURROGATE_SHIFT,
    THINK_TAG_LOOKBEHIND, TOKEN_CHARS, UNICODE_ESCAPE_DIGITS,
};
use protocore::json_utils::{
    Cause, ParseError, atomise, exceeds_nesting_depth, extract_json_slice, is_strict_json_text,
    parse_any, parse_complete_json, parse_complete_json_any, reject_deep_nesting, strip_thinking,
    structured_json_candidates, structured_json_strings,
};

use classes::{PyAtom, depth_arg};
use convert::{py_error, py_text, py_value, text_arg, with_interpreter};

const MODULE: &str = "protocore.json_utils";

// --- the depth bound, thinking, the parses ----------------------------------------------

/// True iff `text` opens more than `max_depth` nested containers.
#[pyfunction]
#[pyo3(name = "_exceeds_nesting_depth")]
fn exceeds_nesting_depth_py(
    text: &Bound<'_, PyAny>,
    max_depth: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let text = text_arg(text, "text")?;
    Ok(exceeds_nesting_depth(
        text.as_bytes(),
        depth_arg(Some(max_depth))?,
    ))
}

/// Raise `JSONNestingDepthExceeded` when `text` is nested too deep.
#[pyfunction]
#[pyo3(name = "_reject_deep_nesting")]
fn reject_deep_nesting_py(
    py: Python<'_>,
    text: &Bound<'_, PyAny>,
    max_depth: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let text = text_arg(text, "text")?;
    reject_deep_nesting(text.as_bytes(), depth_arg(Some(max_depth))?).map_err(|e| py_error(py, e))
}

/// Remove `<thinking>` / `<think>` spans and a `Thinking Process:` prefix.
#[pyfunction]
#[pyo3(name = "strip_thinking")]
fn strip_thinking_py<'py>(
    py: Python<'py>,
    text: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let text = text_arg(text, "text")?;
    py_text(py, &strip_thinking(&text))
}

/// Parse a JSON value; fall back to a Python literal.
#[pyfunction]
#[pyo3(name = "_parse_any", signature = (candidate, *, max_depth = None), text_signature = "(candidate, *, max_depth=200)")]
fn parse_any_py<'py>(
    py: Python<'py>,
    candidate: &Bound<'py, PyAny>,
    max_depth: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let candidate = text_arg(candidate, "candidate")?;
    let depth = depth_arg(max_depth)?;
    let value =
        with_interpreter(|| parse_any(candidate.as_bytes(), depth)).map_err(|e| py_error(py, e))?;
    py_value(py, &value)
}

/// Extract the first balanced JSON object/array slice from mixed text.
#[pyfunction]
#[pyo3(name = "_extract_json_slice", signature = (text, *, max_depth = None), text_signature = "(text, *, max_depth=200)")]
fn extract_json_slice_py<'py>(
    py: Python<'py>,
    text: &Bound<'py, PyAny>,
    max_depth: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let text = text_arg(text, "text")?;
    let depth = depth_arg(max_depth)?;
    let slice = with_interpreter(|| extract_json_slice(text.as_bytes(), depth))
        .map_err(|e| py_error(py, e))?;
    py_text(py, &slice)
}

/// Parse a JSON value (object, array, scalar) - lenient extraction.
#[pyfunction]
#[pyo3(name = "parse_complete_json_any", signature = (text, *, max_depth = None), text_signature = "(text, *, max_depth=200)")]
fn parse_complete_json_any_py<'py>(
    py: Python<'py>,
    text: &Bound<'py, PyAny>,
    max_depth: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let text = text_arg(text, "text")?;
    let depth = depth_arg(max_depth)?;
    let value =
        with_interpreter(|| parse_complete_json_any(&text, depth)).map_err(|e| py_error(py, e))?;
    py_value(py, &value)
}

/// Parse a string that should be a complete JSON object.
#[pyfunction]
#[pyo3(name = "parse_complete_json", signature = (text, *, max_depth = None), text_signature = "(text, *, max_depth=200)")]
fn parse_complete_json_py<'py>(
    py: Python<'py>,
    text: &Bound<'py, PyAny>,
    max_depth: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let text = text_arg(text, "text")?;
    let depth = depth_arg(max_depth)?;
    let dict =
        with_interpreter(|| parse_complete_json(&text, depth)).map_err(|e| py_error(py, e))?;
    py_value(py, &protocore::json_utils::Value::Dict(dict))
}

/// Whether `text` is already a standalone strict JSON value.
#[pyfunction]
#[pyo3(name = "is_strict_json_text", signature = (text, *, max_depth = None), text_signature = "(text, *, max_depth=200)")]
fn is_strict_json_text_py(
    py: Python<'_>,
    text: &Bound<'_, PyAny>,
    max_depth: Option<&Bound<'_, PyAny>>,
) -> PyResult<bool> {
    let text = text_arg(text, "text")?;
    let depth = depth_arg(max_depth)?;
    with_interpreter(|| is_strict_json_text(&text, depth)).map_err(|e| py_error(py, e))
}

/// Extract candidate JSON objects embedded in larger text output.
#[pyfunction]
#[pyo3(name = "structured_json_candidates")]
fn structured_json_candidates_py<'py>(
    py: Python<'py>,
    text: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let text = text_arg(text, "text")?;
    let found =
        with_interpreter(|| structured_json_candidates(&text)).map_err(|e| py_error(py, e))?;
    let out = PyList::empty(py);
    for dict in found {
        out.append(py_value(py, &protocore::json_utils::Value::Dict(dict))?)?;
    }
    Ok(out)
}

/// Best-effort raw JSON candidate strings from mixed text.
#[pyfunction]
#[pyo3(name = "structured_json_strings")]
fn structured_json_strings_py<'py>(
    py: Python<'py>,
    raw_text: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let text = text_arg(raw_text, "raw_text")?;
    let found = with_interpreter(|| structured_json_strings(&text)).map_err(|e| py_error(py, e))?;
    let out = PyList::empty(py);
    for candidate in &found {
        out.append(py_text(py, candidate)?)?;
    }
    Ok(out)
}

/// Split `text` into string-aware atoms.
#[pyfunction]
#[pyo3(name = "_atomise")]
fn atomise_py<'py>(py: Python<'py>, text: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let text = text_arg(text, "text")?;
    let bytes = text.as_bytes();
    let out = PyList::empty(py);
    for atom in atomise(bytes) {
        let piece = protocore::json_utils::PyStr::from_generalized_utf8(
            bytes[atom.start..atom.end].to_vec(),
        )
        .map_err(|_| pyo3::exceptions::PyValueError::new_err("an atom cut a character"))?;
        out.append(Py::new(
            py,
            PyAtom::build(py, atom.kind.name(), &piece, atom.closed)?,
        )?)?;
    }
    Ok(out)
}

// --- helpers over Python objects -------------------------------------------------------

/// Extract text from a generation-shaped object (str, `.text` attr, or dict).
pub(super) fn coerce_generation_text<'py>(
    generation: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = generation.py();
    if generation.is_instance_of::<PyString>() {
        return Ok(generation.clone());
    }
    let text_attr = match generation.getattr("text") {
        Ok(found) => Some(found),
        Err(error) if error.is_instance_of::<PyAttributeError>(py) => None,
        Err(error) => return Err(error),
    };
    if let Some(found) = text_attr.filter(|found| found.is_instance_of::<PyString>()) {
        return Ok(found);
    }
    if generation.is_instance_of::<PyDict>() {
        let found = generation.call_method1("get", ("text",))?;
        if found.is_instance_of::<PyString>() {
            return Ok(found);
        }
    }
    Ok(generation.str()?.into_any())
}

#[pyfunction]
#[pyo3(name = "_coerce_generation_text")]
fn coerce_generation_text_py<'py>(generation: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    coerce_generation_text(generation)
}

/// Coerce an `ast.literal_eval` result to JSON-expressible types.
#[pyfunction]
#[pyo3(name = "_normalise_literal")]
fn normalise_literal<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = value.py();
    if value.is_instance_of::<PyDict>() {
        return crate::rt::depth::level(py, c" in _normalise_literal", || {
            let out = PyDict::new(py);
            for item in value.call_method0("items")?.try_iter()? {
                let (key, item): (Bound<'py, PyAny>, Bound<'py, PyAny>) = item?.extract()?;
                out.set_item(key, normalise_literal(&item)?)?;
            }
            Ok(out.into_any())
        });
    }
    if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
        return crate::rt::depth::level(py, c" in _normalise_literal", || {
            let out = PyList::empty(py);
            for item in value.try_iter()? {
                out.append(normalise_literal(&item?)?)?;
            }
            Ok(out.into_any())
        });
    }
    if value.is_instance_of::<PyString>()
        || value.is_instance_of::<pyo3::types::PyInt>()
        || value.is_instance_of::<PyFloat>()
        || value.is_none()
    {
        return Ok(value.clone());
    }
    Err(py_error(
        py,
        ParseError::OutputParser {
            message: "invalid_json_output".to_string(),
            cause: Cause::Suppressed,
        },
    ))
}

/// Escape a JSON Pointer path segment per RFC 6901.
#[pyfunction]
#[pyo3(name = "_escape_json_pointer_token")]
fn escape_json_pointer_token<'py>(token: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    token
        .call_method1("replace", ("~", "~0"))?
        .call_method1("replace", ("/", "~1"))
}

fn patch<'py>(
    py: Python<'py>,
    op: &str,
    path: &Bound<'py, PyAny>,
    value: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    out.set_item("op", op)?;
    out.set_item("path", path)?;
    if let Some(value) = value {
        out.set_item("value", value)?;
    }
    Ok(out)
}

/// `path or "/"`.
fn root_or<'py>(path: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    Ok(if path.is_truthy()? {
        path.clone()
    } else {
        PyString::new(path.py(), "/").into_any()
    })
}

/// `_json_diff` over Python objects.
pub(super) fn json_diff_objects<'py>(
    old: &Bound<'py, PyAny>,
    new: &Bound<'py, PyAny>,
    path: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let py = old.py();
    crate::rt::depth::level(py, c" in _json_diff", || {
        let patches = PyList::empty(py);
        if !old.get_type().is(new.get_type()) {
            patches.append(patch(py, "replace", &root_or(path)?, Some(new))?)?;
            return Ok(patches);
        }
        if old.is_instance_of::<PyDict>() {
            let set = py.get_type::<PySet>();
            let old_keys = set.call1((old.call_method0("keys")?,))?;
            let new_keys = set.call1((new.call_method0("keys")?,))?;
            let joined = PyString::new(py, "{}/{}");
            for key in old_keys.call_method1("__sub__", (&new_keys,))?.try_iter()? {
                let escaped = escape_json_pointer_token(&key?)?;
                let at = joined.call_method1("format", (path, escaped))?;
                patches.append(patch(py, "remove", &at, None)?)?;
            }
            for key in new_keys.call_method1("__sub__", (&old_keys,))?.try_iter()? {
                let key = key?;
                let escaped = escape_json_pointer_token(&key)?;
                let at = joined.call_method1("format", (path, escaped))?;
                patches.append(patch(py, "add", &at, Some(&new.get_item(&key)?))?)?;
            }
            for key in old_keys.call_method1("__and__", (&new_keys,))?.try_iter()? {
                let key = key?;
                let escaped = escape_json_pointer_token(&key)?;
                let at = joined.call_method1("format", (path, escaped))?;
                for item in
                    json_diff_objects(&old.get_item(&key)?, &new.get_item(&key)?, &at)?.iter()
                {
                    patches.append(item)?;
                }
            }
            return Ok(patches);
        }
        if old.ne(new)? {
            patches.append(patch(py, "replace", &root_or(path)?, Some(new))?)?;
        }
        Ok(patches)
    })
}

/// Compute a lightweight RFC 6902-style diff between JSON values.
#[pyfunction]
#[pyo3(name = "_json_diff", signature = (old, new, path = None), text_signature = "(old, new, path='')")]
fn json_diff_py<'py>(
    old: &Bound<'py, PyAny>,
    new: &Bound<'py, PyAny>,
    path: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let empty = PyString::new(old.py(), "").into_any();
    json_diff_objects(old, new, path.unwrap_or(&empty))
}

// --- registration ----------------------------------------------------------------------

fn frozenset_of_chars<'py>(py: Python<'py>, chars: &str) -> PyResult<Bound<'py, PyFrozenSet>> {
    let items: Vec<String> = chars.chars().map(String::from).collect();
    PyFrozenSet::new(py, &items)
}

pub(super) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    convert::record_python_minor(py)?;
    let namespace = crate::surface::namespace::module(rs, MODULE)?;
    for function in [
        wrap_pyfunction!(exceeds_nesting_depth_py, &namespace)?,
        wrap_pyfunction!(reject_deep_nesting_py, &namespace)?,
        wrap_pyfunction!(strip_thinking_py, &namespace)?,
        wrap_pyfunction!(coerce_generation_text_py, &namespace)?,
        wrap_pyfunction!(parse_any_py, &namespace)?,
        wrap_pyfunction!(normalise_literal, &namespace)?,
        wrap_pyfunction!(extract_json_slice_py, &namespace)?,
        wrap_pyfunction!(parse_complete_json_any_py, &namespace)?,
        wrap_pyfunction!(parse_complete_json_py, &namespace)?,
        wrap_pyfunction!(is_strict_json_text_py, &namespace)?,
        wrap_pyfunction!(structured_json_candidates_py, &namespace)?,
        wrap_pyfunction!(structured_json_strings_py, &namespace)?,
        wrap_pyfunction!(atomise_py, &namespace)?,
        wrap_pyfunction!(escape_json_pointer_token, &namespace)?,
        wrap_pyfunction!(json_diff_py, &namespace)?,
    ] {
        function.setattr("__module__", MODULE)?;
        namespace.add_function(function)?;
    }
    let re = py.import("re")?;
    let ignore_case = re.getattr("IGNORECASE")?;
    for (name, pattern) in [
        ("_THINK_TAG_RE", THINK_TAG_PATTERN),
        ("_THINK_TAG_UNCLOSED_RE", THINK_TAG_UNCLOSED_PATTERN),
        (
            "_THINKING_PROCESS_PREFIX_RE",
            THINKING_PROCESS_PREFIX_PATTERN,
        ),
        ("_JSON_FENCE_RE", JSON_FENCE_PATTERN),
    ] {
        namespace.add(name, re.call_method1("compile", (pattern, &ignore_case))?)?;
    }
    namespace.add(
        "_JSON_SCALARS",
        PyTuple::new(
            py,
            [
                py.get_type::<PyString>().into_any(),
                py.get_type::<pyo3::types::PyInt>().into_any(),
                py.get_type::<PyFloat>().into_any(),
                py.get_type::<PyBool>().into_any(),
                py.None().into_bound(py).get_type().into_any(),
            ],
        )?,
    )?;
    namespace.add("_ATOM_STRING", AtomKind::String.name())?;
    namespace.add("_ATOM_SPACE", AtomKind::Space.name())?;
    namespace.add("_ATOM_CHAR", AtomKind::Char.name())?;
    namespace.add("_JSON_WHITESPACE", JSON_WHITESPACE)?;
    namespace.add("_THINK_TAG_LOOKBEHIND", THINK_TAG_LOOKBEHIND)?;
    for (name, value) in [
        ("_ST_BEFORE", ST_BEFORE),
        ("_ST_VALUE", ST_VALUE),
        ("_ST_OBJ_KEY", ST_OBJ_KEY),
        ("_ST_OBJ_COLON", ST_OBJ_COLON),
        ("_ST_AFTER", ST_AFTER),
        ("_ST_STRING", ST_STRING),
        ("_ST_TOKEN", ST_TOKEN),
        ("_ST_DONE", ST_DONE),
        ("_ESC_NONE", ESC_NONE),
        ("_ESC_BACKSLASH", ESC_BACKSLASH),
        ("_ESC_HEX", ESC_HEX),
    ] {
        namespace.add(name, value)?;
    }
    let escapes = PyDict::new(py);
    for (escape, mapped) in SIMPLE_ESCAPES {
        escapes.set_item(escape.to_string(), mapped.to_string())?;
    }
    namespace.add("_SIMPLE_ESCAPES", escapes)?;
    namespace.add("_HEX_DIGITS", frozenset_of_chars(py, HEX_DIGITS)?)?;
    namespace.add("_TOKEN_CHARS", frozenset_of_chars(py, TOKEN_CHARS)?)?;
    for (name, value) in [
        ("_SURROGATE_HIGH_FIRST", SURROGATE_HIGH_FIRST),
        ("_SURROGATE_HIGH_LAST", SURROGATE_HIGH_LAST),
        ("_SURROGATE_LOW_FIRST", SURROGATE_LOW_FIRST),
        ("_SURROGATE_LOW_LAST", SURROGATE_LOW_LAST),
        ("_SURROGATE_BASE", SURROGATE_BASE),
        ("_SURROGATE_SHIFT", SURROGATE_SHIFT),
    ] {
        namespace.add(name, value)?;
    }
    namespace.add("_UNICODE_ESCAPE_DIGITS", UNICODE_ESCAPE_DIGITS)?;
    classes::register(&namespace)?;
    Ok(())
}
