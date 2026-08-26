// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyModule, PySet};

use protocore::contracts::tool_chunking::{
    is_chunkable_content_mutation, CHUNKABLE_CONTENT_FIELD,
    CHUNKABLE_CONTENT_MUTATION_ALLOWLIST, CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY,
};

#[pyfunction(name = "is_chunkable_content_mutation")]
#[pyo3(signature = (*, tool_name, required, chunkable_flag=None))]
fn py_is_chunkable(
    tool_name: Option<String>,
    required: Option<Vec<String>>,
    chunkable_flag: Option<bool>,
) -> bool {
    is_chunkable_content_mutation(
        tool_name.as_deref(),
        required.as_deref().unwrap_or(&[]),
        chunkable_flag,
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = crate::compat::register_submodule(
        parent,
        "tool_chunking",
        "protocore._native.contracts.tool_chunking",
    )?;
    m.add("CHUNKABLE_CONTENT_FIELD", CHUNKABLE_CONTENT_FIELD)?;
    m.add(
        "CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY",
        CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY,
    )?;
    m.add(
        "CHUNKABLE_CONTENT_MUTATION_ALLOWLIST",
        PySet::new(py, CHUNKABLE_CONTENT_MUTATION_ALLOWLIST.iter().copied())?,
    )?;
    m.add_function(wrap_pyfunction!(py_is_chunkable, &m)?)?;
    Ok(())
}
