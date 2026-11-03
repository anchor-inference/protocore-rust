// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.loop_guard`: the repeated-tail cut, the stream probe,
//! the tool fingerprint and the identical-call limit.
//!
//! The detection is the crate's; this side reads the buffers, the arguments
//! and the constants, and builds the `LoopGuardHit` of the facade.

use std::collections::BTreeMap;

use protocore::runtime::loop_guard::{
    FingerprintArguments, canonical_tool_fingerprint as fingerprint,
    identical_tool_should_block as should_block, inspect_stream_repeat as inspect,
    normalize_passage as normalise, repeating_tail_cut as cut,
};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};

use super::pyvalue::{text_of, value_of};
use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.loop_guard";

/// `" ".join(text.split())`.
#[pyfunction]
fn _normalize_passage(text: &str) -> String {
    normalise(text)
}

/// Return `(kept, stripped_chars)` if `buffer` ends in a repeated passage.
#[pyfunction]
#[pyo3(signature = (buffer, *, min_chars, window_tokens))]
fn repeating_tail_cut(buffer: &str, min_chars: i64, window_tokens: i64) -> (String, i64) {
    cut(buffer, min_chars, window_tokens)
}

/// Cut a repeating tail from text and/or thinking.
#[pyfunction]
fn inspect_stream_repeat<'py>(
    py: Python<'py>,
    text_buffer: &str,
    reasoning_buffer: &str,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let snapshot = snapshot_of(rc)?;
    let (text, reasoning, hit) = inspect(text_buffer, reasoning_buffer, &snapshot);
    let hit = match hit {
        None => py.None().into_bound(py),
        Some(hit) => {
            let kwargs = PyDict::new(py);
            kwargs.set_item("kind", hit.kind.as_str())?;
            kwargs.set_item("nudge_index", hit.nudge_index)?;
            kwargs.set_item("stripped_chars", hit.stripped_chars)?;
            kwargs.set_item("fingerprint", hit.fingerprint)?;
            facade_attr(py, MODULE, "LoopGuardHit")?.call((), Some(&kwargs))?
        }
    };
    PyTuple::new(
        py,
        [
            PyString::new(py, &text).into_any(),
            PyString::new(py, &reasoning).into_any(),
            hit,
        ],
    )
}

/// Stable fingerprint for identical-tool detection.
#[pyfunction]
fn canonical_tool_fingerprint(name: &str, arguments: &Bound<'_, PyAny>) -> PyResult<String> {
    let arguments = match arguments.cast::<PyString>() {
        Ok(text) => FingerprintArguments::Str(text_of(text)?),
        Err(_) => FingerprintArguments::Value(value_of(arguments)?),
    };
    fingerprint(name, &arguments).map_err(|error| match error {
        protocore::json_utils::EncodeError::Value(message) => PyValueError::new_err(message),
        other => PyTypeError::new_err(other.to_string()),
    })
}

/// Return True when this fingerprint has already hit the execute limit.
#[pyfunction]
fn identical_tool_should_block(
    fingerprint: &str,
    prior_counts: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let snapshot = snapshot_of(rc)?;
    if !snapshot.loop_guard_enabled {
        return Ok(false);
    }
    // `prior_counts.get(fingerprint, 0)`: any mapping, one lookup.
    let seen: i64 = prior_counts
        .call_method1("get", (fingerprint, 0))?
        .extract()?;
    let counts = BTreeMap::from([(fingerprint.to_owned(), seen)]);
    Ok(should_block(fingerprint, &counts, &snapshot))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_normalize_passage, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(repeating_tail_cut, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(inspect_stream_repeat, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(canonical_tool_fingerprint, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(identical_tool_should_block, &ns)?,
    )?;
    Ok(())
}
