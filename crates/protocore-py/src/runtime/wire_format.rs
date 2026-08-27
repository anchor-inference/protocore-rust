// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::runtime::wire_format::{self, VARIANT_SNAPSHOT};

use crate::contracts::types::{compaction_source_ref_from_py, compaction_source_ref_to_py};

/// Render a wire-format placeholder string.
///
/// The same inputs always yield the same bytes, so a compacted message reads
/// identically on every replica.
#[pyfunction]
#[pyo3(name = "render_compacted_placeholder")]
#[pyo3(signature = (ref_, variant=VARIANT_SNAPSHOT.to_string()))]
fn render_compacted_placeholder_py(ref_: Bound<'_, PyAny>, variant: String) -> PyResult<String> {
    let source_ref = compaction_source_ref_from_py(&ref_)?;
    Ok(wire_format::render_compacted_placeholder(
        &source_ref,
        &variant,
    ))
}

/// Parse a placeholder string back to a reference plus its variant.
///
/// Returns `None` when the text is not a placeholder. A frame written before
/// the trailing tool-name and preview fields existed still parses.
#[pyfunction]
#[pyo3(name = "parse_compacted_placeholder")]
fn parse_compacted_placeholder_py(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    match wire_format::parse_compacted_placeholder(text)
        .map_err(|e| PyValueError::new_err(e.to_string()))?
    {
        None => Ok(py.None()),
        Some((source_ref, variant)) => {
            let rebuilt = compaction_source_ref_to_py(py, source_ref)?;
            Ok((rebuilt, variant).into_pyobject(py)?.unbind().into_any())
        }
    }
}

/// Return `True` if `text` begins with the wire-format marker.
#[pyfunction]
#[pyo3(name = "is_compacted_placeholder")]
fn is_compacted_placeholder_py(text: &str) -> bool {
    wire_format::is_compacted_placeholder(text)
}

/// URL-safe base64 of a text, whose alphabet holds no separator the frame uses.
#[pyfunction]
#[pyo3(name = "_b64")]
fn b64_py(text: &str) -> String {
    protocore::runtime::wire_format::b64(text)
}

/// The inverse. An empty token is an empty string.
#[pyfunction]
#[pyo3(name = "_unb64")]
fn unb64_py(token: &str) -> PyResult<String> {
    protocore::runtime::wire_format::unb64(token)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "wire_format",
        "protocore._native.runtime.wire_format",
    )?;
    m.add_function(wrap_pyfunction!(render_compacted_placeholder_py, &m)?)?;
    m.add_function(wrap_pyfunction!(parse_compacted_placeholder_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_compacted_placeholder_py, &m)?)?;
    m.add("_MARKER", protocore::runtime::wire_format::MARKER)?;
    m.add(
        "PARSE_PATTERN",
        protocore::runtime::wire_format::parse_pattern(),
    )?;
    m.add_function(wrap_pyfunction!(b64_py, &m)?)?;
    m.add_function(wrap_pyfunction!(unb64_py, &m)?)?;
    Ok(())
}
