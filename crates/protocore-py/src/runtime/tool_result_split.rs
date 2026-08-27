// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::PyModule;
use serde_json::Value;

use protocore::runtime::tool_result_split;

use crate::compat::{json_to_py, py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// Split one result into the body the model reads and the details beside it.
#[pyfunction]
#[pyo3(name = "split_result")]
#[pyo3(signature = (content, *, rc, details=None))]
fn split_result_py(
    py: Python<'_>,
    content: &str,
    rc: Bound<'_, PyAny>,
    details: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let constants = snapshot_from_py(&rc)?;
    let carried: Option<IndexMap<String, Value>> = match details {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => match py_to_value(&obj)? {
            Value::Object(map) => Some(map.into_iter().collect()),
            _ => None,
        },
    };
    let (body, payload) = tool_result_split::split_result(content, &constants, carried.as_ref());
    let carried: Py<PyAny> = match payload {
        None => py.None(),
        Some(map) => json_to_py(
            py,
            &Value::Object(map.into_iter().collect()),
        )?,
    };
    Ok((body, carried).into_pyobject(py)?.unbind().into_any())
}

/// The body the next request carries, which never includes the details.
#[pyfunction]
#[pyo3(name = "llm_content_only")]
#[pyo3(signature = (content, details))]
fn llm_content_only_py(content: &str, details: Bound<'_, PyAny>) -> String {
    let _ = details;
    tool_result_split::llm_content_only(content)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "tool_result_split",
        "protocore._native.runtime.tool_result_split",
    )?;
    m.add_function(wrap_pyfunction!(split_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(llm_content_only_py, &m)?)?;
    Ok(())
}
