// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A probe of the model base, under a private name.
//!
//! `protocore._rs._ModelProbe` is the model base (`frozen_py_model!` with the
//! catalog's declarations) applied to the declaration of
//! `protocore.contracts.types.ToolCallRecord`, so the binding's tests can ask
//! it what they ask the pin's own class and compare the answers. It is not
//! the package's `ToolCallRecord`: the facade keeps that a stand-in until the
//! area that owns the contract builds it, and nothing outside the tests
//! names the probe. The pin's field validator (a cap on `arguments_json`) is
//! the owner's to translate; the probe has none.
//!
//! `_catalog_json_schema(name)` and `_catalog_model_fields(name)` answer
//! from the catalog for any model of the pin, so the tests compare the
//! catalog with the pin's classes model by model.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};
use serde::{Deserialize, Serialize};

use crate::frozen_py_model;

/// The fields of `ToolCallRecord`, as the pin declares them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename = "ToolCallRecord")]
pub struct ToolCallRecord {
    tool_call_id: String,
    name: String,
    arguments_json: String,
    success: bool,
    #[serde(default)]
    duration_ms: i64,
    #[serde(default)]
    error: Option<String>,
}

frozen_py_model!(
    PyModelProbe,
    "ToolCallRecord",
    "protocore._rs",
    ToolCallRecord
);

crate::model_class_meta!(PyModelProbe, "ToolCallRecord");
crate::model_class_copy!(PyModelProbe, "ToolCallRecord", ToolCallRecord);
crate::model_class_validate_json!(PyModelProbe, "ToolCallRecord", ToolCallRecord);

/// The schema the catalog gives for the pin's model `name`, `$defs` and all:
/// what `model_json_schema()` answers on a native model of that name.
#[pyfunction]
fn _catalog_json_schema(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    crate::types::model_meta::json_schema(py, name)
}

/// The `model_fields` the catalog gives for the pin's model `name`.
#[pyfunction]
fn _catalog_model_fields(py: Python<'_>, name: &str) -> PyResult<Py<PyDict>> {
    crate::types::model_meta::declared_fields(py, name)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("_ModelProbe", m.py().get_type::<PyModelProbe>())?;
    m.add_function(wrap_pyfunction!(_catalog_json_schema, m)?)?;
    m.add_function(wrap_pyfunction!(_catalog_model_fields, m)?)?;
    Ok(())
}
