// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyModule};

use protocore::ingress;

use crate::contracts::types::{agent_envelope_from_py, agent_envelope_to_py};

const FACADE: &str = "protocore.ingress";

pyo3::create_exception!(
    ingress,
    EnvelopeParseError,
    PyException,
    "Failed to parse an AgentEnvelope from input."
);

/// Parse a JSON envelope to an `AgentEnvelope`.
///
/// Every failure arrives as `EnvelopeParseError`, including bytes that are not
/// valid UTF-8. Cyrillic and CJK payloads pass through unchanged.
#[pyfunction]
#[pyo3(name = "parse_envelope")]
fn parse_envelope_py(py: Python<'_>, raw: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let parsed = if let Ok(bytes) = raw.cast::<PyBytes>() {
        ingress::parse_envelope_bytes(bytes.as_bytes())
    } else {
        ingress::parse_envelope(&raw.extract::<String>()?)
    };
    match parsed {
        Ok(envelope) => agent_envelope_to_py(py, envelope),
        Err(err) => Err(EnvelopeParseError::new_err(err.0)),
    }
}

/// Serialize an `AgentEnvelope` to JSON, leaving non-ASCII as it is.
#[pyfunction]
#[pyo3(name = "serialize_envelope")]
fn serialize_envelope_py(envelope: Bound<'_, PyAny>) -> PyResult<String> {
    let inner = agent_envelope_from_py(&envelope)?;
    ingress::serialize_envelope(&inner).map_err(|err| EnvelopeParseError::new_err(err.0))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "ingress", "protocore._native.ingress")?;
    let exception = m.py().get_type::<EnvelopeParseError>();
    exception.setattr("__module__", FACADE)?;
    m.add("EnvelopeParseError", exception)?;
    m.add_function(wrap_pyfunction!(parse_envelope_py, &m)?)?;
    m.add_function(wrap_pyfunction!(serialize_envelope_py, &m)?)?;
    Ok(())
}
