// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::runtime::prompt_caching::{self, MAX_BREAKPOINTS};

use crate::compat::{register_submodule, wrap_model};
use crate::runtime::context::compaction::messages_from_py;

/// Compute the cache breakpoints for `messages`.
#[pyfunction]
#[pyo3(name = "apply_system_and_3")]
#[pyo3(signature = (messages, *, cache_ttl="5m".to_string()))]
fn apply_system_and_3_py(
    py: Python<'_>,
    messages: Bound<'_, PyAny>,
    cache_ttl: String,
) -> PyResult<Py<PyAny>> {
    let read = messages_from_py(&messages)?;
    let places = prompt_caching::apply_system_and_3(&read, &cache_ttl);
    let out = PyList::empty(py);
    for place in places {
        out.append(wrap_model(
            py,
            "protocore.contracts.llm",
            "CacheBreakpoint",
            &place,
        )?)?;
    }
    Ok(out.into_any().unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "prompt_caching",
        "protocore._native.runtime.prompt_caching",
    )?;
    m.add("MAX_BREAKPOINTS", MAX_BREAKPOINTS)?;
    m.add_function(wrap_pyfunction!(apply_system_and_3_py, &m)?)?;
    Ok(())
}
