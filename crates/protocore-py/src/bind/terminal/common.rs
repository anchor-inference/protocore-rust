// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Conversions the terminal modules share.

use protocore::contracts::types::ToolCall;
use protocore::runtime::query_engine::QueryEngine;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet};
use serde::de::DeserializeOwned;

use crate::engine::core::QueryEngineCore;
use crate::types::pydantic::json_from_py;

/// The crate engine behind a native engine object.
pub(crate) fn native_engine(engine: &Bound<'_, PyAny>) -> PyResult<QueryEngine> {
    match engine.cast::<QueryEngineCore>() {
        Ok(core) => Ok(core.get().engine("engine")?.clone()),
        Err(_) => Err(PyTypeError::new_err(format!(
            "expected the native QueryEngine, got {}",
            engine.get_type().qualname()?
        ))),
    }
}

/// A Pydantic model of the facade as the crate's serde type.
pub(crate) fn model<T: DeserializeOwned>(obj: &Bound<'_, PyAny>) -> PyResult<T> {
    let kwargs = PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    let dumped = obj.call_method("model_dump", (), Some(&kwargs))?;
    serde_json::from_value(json_from_py(&dumped)?).map_err(|e| PyTypeError::new_err(e.to_string()))
}

/// A `ToolCall` of the facade.
pub(crate) fn tool_call(obj: &Bound<'_, PyAny>) -> PyResult<ToolCall> {
    model(obj)
}

/// A `frozenset[str]`.
pub(crate) fn frozenset<'py, I>(py: Python<'py>, items: I) -> PyResult<Bound<'py, PyFrozenSet>>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let items: Vec<String> = items.into_iter().map(|s| s.as_ref().to_string()).collect();
    PyFrozenSet::new(py, &items)
}

/// `get_logger(module)`, for the module's `_logger`.
pub(crate) fn logger(py: Python<'_>, module: &str) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("protocore.logging_utils")?
        .call_method1("get_logger", (module,))?
        .unbind())
}
