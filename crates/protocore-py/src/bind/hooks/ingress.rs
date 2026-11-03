// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.ingress`: `parse_envelope` and `serialize_envelope`.
//!
//! The steps are the reference's, each made by the object that answers for
//! it in the wheel: the UTF-8 decode is Python's (its `UnicodeDecodeError`
//! text is the message), the JSON parse is `protocore.json_utils.
//! parse_complete_json` (the extension's), the validation is
//! `AgentEnvelope.model_validate` (the facade's model), the encoding of
//! `serialize_envelope` is `json.dumps` with the reference's arguments. Only an
//! `OutputParserException` and a `ValidationError` become an
//! `EnvelopeParseError`, chained `from` the original; anything else the
//! parse raises reaches the caller as itself, as in the reference. The
//! crate's `protocore::ingress` is the same parse for a Rust caller.

use pyo3::exceptions::PyUnicodeDecodeError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.ingress";

fn envelope_error(py: Python<'_>, message: String, cause: PyErr) -> PyErr {
    let err =
        match facade_attr(py, MODULE, "EnvelopeParseError").and_then(|cls| cls.call1((message,))) {
            Ok(value) => PyErr::from_value(value),
            Err(err) => return err,
        };
    err.set_cause(py, Some(cause));
    err
}

/// Parse a JSON envelope to an `AgentEnvelope`; `EnvelopeParseError` on any
/// failure.
#[pyfunction]
fn parse_envelope(py: Python<'_>, raw: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let text = if raw.is_instance_of::<PyBytes>() {
        match raw.call_method1("decode", ("utf-8",)) {
            Ok(text) => text,
            Err(err) if err.is_instance_of::<PyUnicodeDecodeError>(py) => {
                let message = format!("envelope is not valid UTF-8: {}", err.value(py));
                return Err(envelope_error(py, message, err));
            }
            Err(err) => return Err(err),
        }
    } else {
        raw.clone()
    };
    let data = match facade_attr(py, "protocore.json_utils", "parse_complete_json")?.call1((text,))
    {
        Ok(data) => data,
        Err(err) => {
            let parser_error = facade_attr(py, "protocore.json_utils", "OutputParserException")?;
            if err.value(py).is_instance(&parser_error)? {
                let message = format!("invalid JSON envelope: {}", err.value(py));
                return Err(envelope_error(py, message, err));
            }
            return Err(err);
        }
    };
    let model = facade_attr(py, "protocore.contracts.types", "AgentEnvelope")?;
    match model.call_method1("model_validate", (data,)) {
        Ok(envelope) => Ok(envelope.unbind()),
        Err(err) => {
            let validation_error = py.import("pydantic")?.getattr("ValidationError")?;
            if err.value(py).is_instance(&validation_error)? {
                let message = format!("envelope schema mismatch: {}", err.value(py));
                return Err(envelope_error(py, message, err));
            }
            Err(err)
        }
    }
}

/// Serialize an `AgentEnvelope` to JSON (UTF-8, `ensure_ascii=False`,
/// compact separators).
///
/// The dump is the model's, the encoding Python's `json.dumps` with the
/// reference's arguments: `metadata` holds any value the model accepts -
/// integers of any size, floats in their `repr`, non-`str` keys, NaN - and
/// the encoder's answer for each of them (and its `TypeError` for the rest)
/// is the reference's by construction. A Rust caller has
/// `protocore::ingress::serialize_envelope`.
#[pyfunction]
fn serialize_envelope(py: Python<'_>, envelope: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mode = PyDict::new(py);
    mode.set_item("mode", "json")?;
    let dumped = envelope.call_method("model_dump", (), Some(&mode))?;
    let options = PyDict::new(py);
    options.set_item("ensure_ascii", false)?;
    options.set_item("separators", (",", ":"))?;
    Ok(py
        .import("json")?
        .call_method("dumps", (dumped,), Some(&options))?
        .unbind())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(parse_envelope, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(serialize_envelope, &ns)?)?;
    Ok(())
}
