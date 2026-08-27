// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::contracts::references as references;
use protocore::contracts::references::{normalize_ref, strip_sublocator};

#[pyfunction(name = "normalize_ref")]
#[pyo3(signature = (s, *, strip_extension=false, casefold=false))]
fn py_normalize_ref(s: Bound<'_, PyAny>, strip_extension: bool, casefold: bool) -> String {
    match s.extract::<String>() {
        Ok(text) => normalize_ref(&text, strip_extension, casefold),
        Err(_) => String::new(),
    }
}

#[pyfunction(name = "strip_sublocator")]
fn py_strip_sublocator(s: &str) -> String {
    strip_sublocator(s)
}

/// Strip one layer of matched enclosing quotes or backticks.
#[pyfunction(name = "_strip_enclosing_quotes")]
fn py_strip_enclosing_quotes(s: &str) -> String {
    references::strip_enclosing_quotes(s).to_string()
}

/// Decode one `%XX` escape iff it stands for an unreserved octet.
///
/// A reserved or structural octet is handed back verbatim, so decoding can
/// never forge path structure that was not written.
#[pyfunction(name = "_decode_unreserved_escape")]
fn py_decode_unreserved_escape(matched: &Bound<'_, PyAny>) -> PyResult<String> {
    let hex: String = matched.call_method1("group", (1,))?.extract()?;
    let whole: String = matched.call_method1("group", (0,))?.extract()?;
    Ok(references::decode_unreserved_escape(&hex, &whole))
}

/// Percent-decode only the unreserved escapes, leaving structure encoded.
#[pyfunction(name = "_percent_decode_unreserved")]
fn py_percent_decode_unreserved(s: &str) -> String {
    references::percent_decode_unreserved(s)
}

/// RFC 3986 remove_dot_segments over a path.
#[pyfunction(name = "_remove_dot_segments")]
fn py_remove_dot_segments(path: &str) -> String {
    references::remove_dot_segments(path)
}

/// Drop the final extension of the last segment only.
#[pyfunction(name = "_strip_final_extension")]
fn py_strip_final_extension(path: &str) -> String {
    references::strip_final_extension(path)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = crate::compat::register_submodule(
        parent,
        "references",
        "protocore._native.contracts.references",
    )?;
    m.add_function(wrap_pyfunction!(py_normalize_ref, &m)?)?;
    m.add_function(wrap_pyfunction!(py_strip_sublocator, &m)?)?;
    let re = py.import("re")?;
    // Python tests import SUBLOCATOR_RE; provide a compatible pattern object.
    let compiled = re.call_method1("compile", (r"((?<!&)#.*|:\d+(?::\d+)?)$",))?;
    m.add("SUBLOCATOR_RE", compiled)?;
    m.add_function(wrap_pyfunction!(py_strip_enclosing_quotes, &m)?)?;
    m.add_function(wrap_pyfunction!(py_decode_unreserved_escape, &m)?)?;
    m.add_function(wrap_pyfunction!(py_percent_decode_unreserved, &m)?)?;
    m.add_function(wrap_pyfunction!(py_remove_dot_segments, &m)?)?;
    m.add_function(wrap_pyfunction!(py_strip_final_extension, &m)?)?;
    m.add(
        "_QUOTE_CHARS",
        pyo3::types::PyTuple::new(py, references::QUOTE_CHARS.iter().map(|c| c.to_string()))?,
    )?;
    m.add(
        "_UNRESERVED",
        pyo3::types::PyFrozenSet::new(py, references::UNRESERVED.chars().map(|c| c.to_string()))?,
    )?;
    m.add("PERCENT_ESCAPE_PATTERN", references::PERCENT_ESCAPE_PATTERN)?;
    Ok(())
}
