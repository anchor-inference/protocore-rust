// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore._native.estimate_tokens`: the native estimator the pin's
//! `runtime/token_counting.py` imports when it is installed (the contract is
//! the pin's `_native.pyi`).
//!
//! It answers exactly what the pin's `estimate_tokens_python` answers, errors
//! included: a zero ratio is Python's `ZeroDivisionError`, an infinite or NaN
//! sum the error `round()` raises, and a sum beyond `i64` an integer of any
//! size, as Python's `int` is.

use pyo3::exceptions::PySystemError;
use pyo3::prelude::*;
use pyo3::types::{PyFloat, PyModule, PyString};

use crate::types::interpreter;
use protocore::runtime::token_counting::{
    EstimateError, TokenRatios, estimate_sum, round_estimate,
};

/// The text as characters. A Python `str` may hold lone surrogates, which
/// UTF-8 cannot; each is one character of no class the estimate costs
/// separately (Latin), so it is read as `?`, which is the same.
fn characters(text: &Bound<'_, PyString>) -> PyResult<String> {
    match text.to_str() {
        Ok(valid) => Ok(valid.to_string()),
        Err(_) => {
            let bytes = text.call_method1("encode", ("utf-8", "replace"))?;
            Ok(String::from_utf8_lossy(bytes.extract::<&[u8]>()?).into_owned())
        }
    }
}

/// The error the pin's arithmetic raises, raised by the interpreter: a
/// division of a float by zero, or `round()` of an infinite or NaN float.
fn python_error(py: Python<'_>, error: EstimateError) -> PyErr {
    let rounded = |value: f64| match PyFloat::new(py, value).call_method0("__round__") {
        Err(error) => error,
        Ok(_) => PySystemError::new_err(format!("the interpreter rounded {value}")),
    };
    match error {
        EstimateError::ZeroRatio => interpreter::float_division_by_zero(py, 1.0),
        EstimateError::Infinite => rounded(f64::INFINITY),
        EstimateError::NotANumber => rounded(f64::NAN),
    }
}

/// Token estimate for `text` under the given chars-per-token ratios.
#[pyfunction]
fn estimate_tokens(
    py: Python<'_>,
    text: &Bound<'_, PyString>,
    latin: f64,
    cyrillic: f64,
    cyrillic_json_escape: f64,
    cjk: f64,
    json_struct: f64,
) -> PyResult<Py<PyAny>> {
    let text = characters(text)?;
    let ratios = TokenRatios {
        latin,
        cyrillic,
        cyrillic_json_escape,
        cjk,
        json_struct,
    };
    let Some(sum) = estimate_sum(&text, &ratios).map_err(|error| python_error(py, error))? else {
        return Ok(0i64.into_pyobject(py)?.into_any().unbind());
    };
    match round_estimate(sum).map_err(|error| python_error(py, error))? {
        Some(tokens) => Ok(tokens.into_pyobject(py)?.into_any().unbind()),
        // Past i64: Python's int of the rounded float, which is exact.
        None => Ok(py
            .get_type::<pyo3::types::PyInt>()
            .call1((PyFloat::new(py, sum.round_ties_even()),))?
            .unbind()),
    }
}

pub(super) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let module = crate::surface::namespace::module(rs, "protocore._native")?;
    module.add_function(wrap_pyfunction!(estimate_tokens, &module)?)?;
    Ok(())
}
