// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `LoopConstants` as a Python object.
//!
//! The class is the model base of the types area (`frozen_py_model!`) over
//! the crate's snapshot, held as `Arc<LoopConstants>`: a copy of the Python
//! object, a `model_copy` and the turn share one value rather than cloning 264
//! fields. What the class declares (`model_fields`, `model_json_schema`)
//! comes from the model catalog read off the pin; what an instance holds is
//! the crate's value; the checks are the crate's `validate()` - each field's
//! constraints, then the relationships between fields.

use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use protocore::contracts::runtime_constants::{FIELD_NAMES, LoopConstants, long_run_loop_guard};

use crate::frozen_py_model;
use crate::types::pydantic::{json_from_py, json_to_py};

/// The snapshot a Python `LoopConstants` holds: shared, never copied.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopConstantsValue(pub Arc<LoopConstants>);

impl Serialize for LoopConstantsValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

/// Reading a document is the types only (lax coercion, unknown names
/// refused): the constructor runs the checks after it, `model_copy` does not.
impl<'de> Deserialize<'de> for LoopConstantsValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let document = Map::<String, Value>::deserialize(deserializer)?;
        LoopConstants::read_document(document)
            .map(|value| Self(Arc::new(value)))
            .map_err(serde::de::Error::custom)
    }
}

fn checks(value: &LoopConstantsValue) -> Result<(), String> {
    value.0.validate().map_err(|error| error.to_string())
}

frozen_py_model!(
    PyLoopConstants,
    "LoopConstants",
    "protocore.contracts.runtime_constants",
    LoopConstantsValue,
    interned = [],
    host = [],
    validate = checks,
);

crate::model_class_meta!(PyLoopConstants, "LoopConstants");

#[pymethods]
impl PyLoopConstants {
    /// Constants for runs of hundreds of turns: `LONG_RUN_LOOP_GUARD` over
    /// the defaults, `overrides` over both, validated as a constructor is.
    #[classmethod]
    #[pyo3(signature = (**overrides))]
    fn long_run(
        cls: &Bound<'_, PyType>,
        overrides: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let merged = long_run_guard(py)?;
        if let Some(overrides) = overrides {
            merged.update(overrides.as_mapping())?;
        }
        Ok(cls.call_method1("model_validate", (merged,))?.unbind())
    }
}

/// `LONG_RUN_LOOP_GUARD` as the reference binds it: a fresh `dict`.
pub(crate) fn long_run_guard(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    Ok(json_to_py(py, &Value::Object(long_run_loop_guard()))?
        .into_bound(py)
        .cast_into::<PyDict>()?)
}

/// The Python class `LoopConstants`.
pub(crate) fn loop_constants_class(py: Python<'_>) -> Bound<'_, PyType> {
    py.get_type::<PyLoopConstants>()
}

/// The snapshot `obj` stands for, shared.
///
/// A native `LoopConstants` (or a subclass) hands over its own value. Any
/// other object is read the way the reference's code reads it - field by
/// field, by attribute - into a snapshot without checks, a field it does not
/// carry taking its default: a host or a test may pass a stand-in that only
/// carries the fields the callee reads.
pub(crate) fn snapshot_of(obj: &Bound<'_, PyAny>) -> PyResult<Arc<LoopConstants>> {
    if let Ok(native) = obj.cast::<PyLoopConstants>() {
        return Ok(native.get().inner.0.clone());
    }
    let mut document = Map::new();
    for name in FIELD_NAMES {
        if let Ok(value) = obj.getattr(name)
            && let Ok(json) = json_from_py(&value)
        {
            document.insert(name.to_string(), json);
        }
    }
    LoopConstants::read_document(document)
        .map(Arc::new)
        .map_err(|error| pyo3::exceptions::PyTypeError::new_err(error.to_string()))
}

pub(crate) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    let module = crate::surface::namespace::module(rs, "protocore.contracts.runtime_constants")?;
    module.add("LoopConstants", py.get_type::<PyLoopConstants>())?;
    module.add("LONG_RUN_LOOP_GUARD", long_run_guard(py)?)?;
    Ok(())
}
