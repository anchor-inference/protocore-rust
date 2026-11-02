// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::runtime::token_counting::{self, LanguageProfile};

use crate::compat::{facade_member, pydantic_validation_error};
use crate::contracts::runtime_constants::snapshot_from_py;

const FACADE: &str = "protocore.runtime.token_counting";

/// Read a profile off whatever the caller passed; the facade's members are
/// strings, so anything that reads as one is accepted.
fn profile_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LanguageProfile> {
    let text = match obj
        .getattr("value")
        .ok()
        .and_then(|v| v.extract::<String>().ok())
    {
        Some(text) => text,
        None => obj.extract::<String>()?,
    };
    LanguageProfile::parse(&text).ok_or_else(|| {
        pydantic_validation_error(
            obj.py(),
            "LanguageProfile",
            &format!("unknown language profile: {text}"),
        )
    })
}

fn profile_to_py(py: Python<'_>, profile: LanguageProfile) -> PyResult<Py<PyAny>> {
    facade_member(py, FACADE, "LanguageProfile", profile.as_str())
}

/// Classify `text` into a `LanguageProfile`.
#[pyfunction]
#[pyo3(name = "detect_profile")]
fn detect_profile_py(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    profile_to_py(py, token_counting::detect_profile(text))
}

/// Return the chars-per-token ratio for a profile from a snapshot.
#[pyfunction]
#[pyo3(name = "chars_per_token")]
fn chars_per_token_py(profile: Bound<'_, PyAny>, rc: Bound<'_, PyAny>) -> PyResult<f64> {
    let snapshot = snapshot_from_py(&rc)?;
    Ok(token_counting::chars_per_token(
        profile_from_py(&profile)?,
        &snapshot,
    ))
}

/// Estimate the token count of `text` by partitioning it per profile.
#[pyfunction]
#[pyo3(name = "estimate_tokens")]
fn estimate_tokens_py(text: &str, rc: Bound<'_, PyAny>) -> PyResult<i64> {
    let snapshot = snapshot_from_py(&rc)?;
    Ok(token_counting::estimate_tokens(text, &snapshot))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "token_counting",
        "protocore._native.runtime.token_counting",
    )?;
    m.add_function(wrap_pyfunction!(detect_profile_py, &m)?)?;
    m.add_function(wrap_pyfunction!(chars_per_token_py, &m)?)?;
    m.add_function(wrap_pyfunction!(estimate_tokens_py, &m)?)?;
    use protocore::runtime::token_counting as counting;
    m.add(
        "CYRILLIC_JSON_ESCAPE_PATTERN",
        counting::CYRILLIC_JSON_ESCAPE_PATTERN,
    )?;
    m.add("CYRILLIC_PATTERN", counting::CYRILLIC_PATTERN)?;
    m.add("CJK_PATTERN", counting::CJK_PATTERN)?;
    m.add("JSON_STRUCT_CHARS", counting::JSON_STRUCT_CHARS)?;
    Ok(())
}
