// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};
use serde_json::Value;

use protocore::contracts::RuntimeConstants;
use protocore::contracts::runtime_constants::{FIELDS, FieldSpec};

use crate::compat::{
    GivenFields, dump_json, dump_value, frozen_error, json_to_py, load_json, py_to_value,
    pydantic_validation_error,
};

/// What one declared field says about itself, for a caller reading the model
/// rather than an instance. Carries the description a dashboard row shows and
/// the default it falls back to — the part of pydantic's field object the
/// snapshot's own callers read.
#[pyclass(frozen, name = "FieldInfo", module = "protocore.contracts.runtime_constants")]
struct PyFieldInfo {
    spec: &'static FieldSpec,
    default: Value,
}

#[pymethods]
impl PyFieldInfo {
    #[getter]
    fn description(&self) -> Option<&'static str> {
        if self.spec.description.is_empty() {
            None
        } else {
            Some(self.spec.description)
        }
    }

    #[getter]
    fn annotation(&self) -> &'static str {
        self.spec.annotation
    }

    #[getter]
    fn default(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.default)
    }

    /// Every field of the snapshot carries a default, so none is ever required.
    fn is_required(&self) -> bool {
        false
    }

    fn __repr__(&self) -> String {
        format!(
            "FieldInfo(annotation={}, required=False)",
            self.spec.annotation
        )
    }
}

#[pyclass(frozen, name = "RuntimeConstants", module = "protocore.contracts.runtime_constants")]
#[derive(Clone)]
pub(crate) struct PyRuntimeConstants {
    pub(crate) inner: RuntimeConstants,
    given: GivenFields,
}

/// Read a snapshot back out of whatever a caller passed: the native class
/// itself, or anything that dumps to the same field names.
pub(crate) fn snapshot_from_py(obj: &Bound<'_, PyAny>) -> PyResult<RuntimeConstants> {
    if let Ok(own) = obj.cast::<PyRuntimeConstants>() {
        return Ok(own.get().inner.clone());
    }
    let value = if obj.hasattr("model_dump")? {
        py_to_value(&obj.call_method0("model_dump")?)?
    } else {
        py_to_value(obj)?
    };
    serde_json::from_value(value)
        .map_err(|e| pydantic_validation_error(obj.py(), "RuntimeConstants", &e.to_string()))
}

/// Hand a snapshot back as the native class.
pub(crate) fn wrap_snapshot(py: Python<'_>, inner: RuntimeConstants) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, PyRuntimeConstants { inner, given: GivenFields::unrecorded() })?.into_any())
}

#[pymethods]
impl PyRuntimeConstants {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let mut value = dump_value(&RuntimeConstants::default())?;
        if let Some(kwargs) = kwargs {
            let extra = py_to_value(kwargs.as_any())?;
            if let (Value::Object(base), Value::Object(over)) = (&mut value, extra) {
                for (k, v) in over {
                    if !base.contains_key(&k) {
                        return Err(pydantic_validation_error(
                            py,
                            "RuntimeConstants",
                            &format!("Extra inputs are not permitted [{k}]"),
                        ));
                    }
                    base.insert(k, v);
                }
            }
        }
        let inner: RuntimeConstants = serde_json::from_value(value)
            .map_err(|e| pydantic_validation_error(py, "RuntimeConstants", &e.to_string()))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(py, "RuntimeConstants", &e))?;
        Ok(Self { inner, given: GivenFields::from_kwargs(kwargs)? })
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let dump = dump_value(&self.inner)?;
        match dump.get(name) {
            Some(v) => json_to_py(py, v),
            None => Err(pyo3::exceptions::PyAttributeError::new_err(name.to_string())),
        }
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "RuntimeConstants"))
    }

    /// Two snapshots carrying the same values are the same snapshot: a host
    /// rebuilds one on every invalidation, and identity would call every
    /// rebuild a change.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    /// Hash the serialisation, so two equal snapshots always agree.
    fn __hash__(&self) -> PyResult<isize> {
        let payload = dump_json(&self.inner)?;
        Ok(payload
            .as_bytes()
            .iter()
            .fold(0isize, |acc, b| acc.wrapping_mul(31).wrapping_add(*b as isize)))
    }

    /// The declared fields, in declaration order. A name absent from here is a
    /// name the snapshot does not carry, and a producer sending it is refused.
    #[classattr]
    fn model_fields(py: Python<'_>) -> PyResult<Py<PyDict>> {
        let defaults = dump_value(&RuntimeConstants::default())?;
        let out = PyDict::new(py);
        for spec in FIELDS.iter() {
            let default = defaults.get(spec.name).cloned().unwrap_or(Value::Null);
            out.set_item(spec.name, Py::new(py, PyFieldInfo { spec, default })?)?;
        }
        Ok(out.unbind())
    }

    #[classmethod]
    #[pyo3(signature = (**_kwargs))]
    fn model_json_schema(
        cls: &Bound<'_, PyType>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let defaults = dump_value(&RuntimeConstants::default())?;
        let mut properties = serde_json::Map::new();
        for spec in FIELDS.iter() {
            let mut property = serde_json::Map::new();
            property.insert("type".into(), Value::String(spec.json_type.to_string()));
            if let Some(item) = spec.item_type {
                let mut items = serde_json::Map::new();
                items.insert("type".into(), Value::String(item.to_string()));
                property.insert("items".into(), Value::Object(items));
            }
            if !spec.allowed_values.is_empty() {
                property.insert(
                    "enum".into(),
                    Value::Array(
                        spec.allowed_values
                            .iter()
                            .map(|v| Value::String((*v).to_string()))
                            .collect(),
                    ),
                );
            }
            for (key, bound) in [
                ("exclusiveMinimum", spec.exclusive_minimum),
                ("minimum", spec.minimum),
                ("maximum", spec.maximum),
            ] {
                let Some(value) = bound else { continue };
                // The bound of an integer field is an integer, the way the
                // field it bounds is: a whole number written as a fraction
                // reads as a different kind of limit.
                let number = if spec.json_type == "integer" && value.fract() == 0.0 {
                    Some(serde_json::Number::from(value as i64))
                } else {
                    serde_json::Number::from_f64(value)
                };
                if let Some(number) = number {
                    property.insert(key.into(), Value::Number(number));
                }
            }
            if let Some(min_length) = spec.min_length {
                property.insert("minLength".into(), Value::Number(min_length.into()));
            }
            if !spec.description.is_empty() {
                property.insert(
                    "description".into(),
                    Value::String(spec.description.to_string()),
                );
            }
            if let Some(default) = defaults.get(spec.name) {
                property.insert("default".into(), default.clone());
            }
            properties.insert(spec.name.to_string(), Value::Object(property));
        }
        let mut schema = serde_json::Map::new();
        schema.insert(
            "title".into(),
            Value::String("RuntimeConstants".to_string()),
        );
        schema.insert("type".into(), Value::String("object".to_string()));
        schema.insert("additionalProperties".into(), Value::Bool(false));
        schema.insert("properties".into(), Value::Object(properties));
        json_to_py(py, &Value::Object(schema))
    }

    #[getter]
    fn tool_action_preconditions_specs(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .tool_action_preconditions_specs
            .iter()
            .map(|s| {
                crate::contracts::tool_action_preconditions::wrap_spec(py, s.clone())
                    .map(|p| p.into_any())
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }

    #[getter]
    fn terminal_answer_validation_specs(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .terminal_answer_validation_specs
            .iter()
            .map(|s| {
                crate::contracts::terminal_answer_validation::wrap_spec(py, s.clone())
                    .map(|p| p.into_any())
            })
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.unbind().into_any())
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        crate::compat::model_dump_stated(
            py,
            &self.inner,
            &RuntimeConstants::default(),
            &self.given,
            args,
            kwargs,
        )
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        &self,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        crate::compat::model_dump_json_stated(
            &self.inner,
            &RuntimeConstants::default(),
            &self.given,
            args,
            kwargs,
        )
    }

    /// A copy of this configuration with some values replaced.
    ///
    /// The whole set is validated again on the way back, so a replacement that
    /// contradicts one of the relationships between the values is refused here
    /// rather than at the seam that later reads it.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<PyAny>> {
        // Every value is a scalar or a tuple of them, so a deep copy and a
        // shallow one are the same copy.
        let _ = deep;
        let mut fields = match dump_value(&self.inner)? {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        if let Some(update) = update {
            for (key, value) in update.iter() {
                fields.insert(key.extract()?, py_to_value(&value)?);
            }
        }
        let inner: RuntimeConstants = serde_json::from_value(Value::Object(fields))
            .map_err(|e| pydantic_validation_error(py, "RuntimeConstants", &e.to_string()))?;
        Ok(Py::new(py, Self { inner, given: self.given.with(update)? })?.into_any())
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let mut base = dump_value(&RuntimeConstants::default())?;
        let extra = py_to_value(&obj)?;
        if let (Value::Object(b), Value::Object(o)) = (&mut base, extra) {
            for (k, v) in o {
                b.insert(k, v);
            }
        }
        let inner: RuntimeConstants = serde_json::from_value(base)
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e.to_string()))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        Ok(Py::new(cls.py(), Self { inner, given: GivenFields::from_py(&obj)? })?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: RuntimeConstants = load_json(text)
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        let given = GivenFields::from_value(
            &serde_json::from_str(text).unwrap_or(serde_json::Value::Null),
        );
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "runtime_constants",
        "protocore._native.contracts.runtime_constants",
    )?;
    m.add_class::<PyRuntimeConstants>()?;
    Ok(())
}
