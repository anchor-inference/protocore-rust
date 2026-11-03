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
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyModule, PyType};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use protocore::contracts::runtime_constants::{
    DECLARED_CONSTRAINTS, DECLARED_EXTRAS, FIELD_NAMES, LoopConstants, long_run_loop_guard,
};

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

crate::model_class_schema!(PyLoopConstants, "LoopConstants");
crate::model_class_text!(PyLoopConstants, "LoopConstants");

/// `LoopConstants.model_fields`: Pydantic's own `FieldInfo` of every field.
///
/// What a caller reflecting the class reads off a field is the reference's
/// `FieldInfo` surface - its `metadata` (the bound objects), its
/// `json_schema_extra`, `get_default()`, `is_required()` - so each field is a
/// real `pydantic.fields.FieldInfo` built from the annotation and description
/// the model catalog carries, the default an instance reads back, and the
/// constraints and extras the field declares (`DECLARED_CONSTRAINTS`,
/// `DECLARED_EXTRAS`, read off the pin with the rest of the crate's value).
/// They are built on first use - building one resolves annotations in the modules of
/// the package, which cannot be imported while the extension itself loads -
/// and once, so a field read twice is the same object.
#[pyclass(
    frozen,
    mapping,
    name = "_ModelFields",
    module = "protocore.contracts.runtime_constants"
)]
struct LoopFieldInfos {
    built: PyOnceLock<Py<PyDict>>,
}

impl LoopFieldInfos {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let built = self.built.get_or_try_init(py, || build_field_infos(py))?;
        Ok(built.bind(py).clone())
    }
}

fn build_field_infos(py: Python<'_>) -> PyResult<Py<PyDict>> {
    let declared = crate::types::model_meta::declared_fields(py, "LoopConstants")?;
    let field = py.import("pydantic")?.getattr("Field")?;
    let field_info = py.import("pydantic.fields")?.getattr("FieldInfo")?;
    // The defaults as an instance reads them back: the crate's values,
    // which the catalog of the pin resolved (a default that names a
    // constant of another module included).
    let defaults = py.get_type::<PyLoopConstants>().call0()?;
    let out = PyDict::new(py);
    for (name, info) in declared.bind(py).iter() {
        let name: String = name.extract()?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("default", defaults.getattr(name.as_str())?)?;
        let description = info.getattr("description")?;
        if !description.is_none() {
            kwargs.set_item("description", description)?;
        }
        if let Some((_, extra)) = DECLARED_EXTRAS.iter().find(|(field, _)| *field == name) {
            let extra: Value = serde_json::from_str(extra)
                .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
            kwargs.set_item("json_schema_extra", json_to_py(py, &extra)?)?;
        }
        for (_, keyword, written) in DECLARED_CONSTRAINTS
            .iter()
            .filter(|(field, _, _)| *field == name)
        {
            // The value as written: `0.0` stays a float and `0` an int.
            let value: Value = serde_json::from_str(written)
                .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
            kwargs.set_item(*keyword, json_to_py(py, &value)?)?;
        }
        let stated = field.call((), Some(&kwargs))?;
        let annotation = info.getattr("annotation")?;
        out.set_item(
            name,
            field_info.call_method1("from_annotated_attribute", (annotation, stated))?,
        )?;
    }
    Ok(out.unbind())
}

#[pymethods]
impl LoopFieldInfos {
    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        name: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.as_any().get_item(name)
    }

    fn __contains__(&self, py: Python<'_>, name: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.fields(py)?.contains(name)
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.fields(py)?.len())
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.fields(py)?.as_any().try_iter()?.into_any())
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.fields(py)?.as_any().eq(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.fields(py)?.repr()?.to_string())
    }

    fn keys<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("keys")
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("values")
    }

    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("items")
    }

    #[pyo3(signature = (name, default=None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        name: &Bound<'py, PyAny>,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method1("get", (name, default))
    }

    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("copy")
    }
}

#[pymethods]
impl PyLoopConstants {
    #[classattr]
    fn model_fields() -> LoopFieldInfos {
        LoopFieldInfos {
            built: PyOnceLock::new(),
        }
    }
}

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
    py.import("collections.abc")?
        .getattr("Mapping")?
        .call_method1("register", (py.get_type::<LoopFieldInfos>(),))?;
    Ok(())
}
