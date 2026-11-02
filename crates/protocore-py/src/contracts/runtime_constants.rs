// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};
use serde_json::Value;

use protocore::contracts::RuntimeConstants;
use protocore::contracts::runtime_constants::{DESCRIPTION, FIELDS, FieldSpec};

use crate::compat::{
    GivenFields, dump_json, dump_value, frozen_error, json_to_py, load_json, py_to_value,
    pydantic_validation_error,
};
use crate::model_meta::PyFieldInfo;

/// The model a sequence field holds, when it holds models rather than scalars.
fn element_model(annotation: &str) -> Option<&'static str> {
    let inner = annotation
        .strip_prefix("list[")
        .or_else(|| annotation.strip_prefix("tuple["))?
        .trim_end_matches(']')
        .trim_end_matches(", ...")
        .trim();
    crate::model_meta::model_name(inner)
}

/// A field's title, as a schema states it when the field states none.
///
/// The first letter of every run of letters is capitalised and the separators
/// become spaces — so a digit starts a new run, and `k8s` titles as `K8S`.
fn titled(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut after_letter = false;
    for ch in name.chars() {
        if ch.is_alphabetic() {
            if after_letter {
                out.extend(ch.to_lowercase());
            } else {
                out.extend(ch.to_uppercase());
            }
            after_letter = true;
            continue;
        }
        after_letter = false;
        out.push(if ch == '_' { ' ' } else { ch });
    }
    out
}

/// The same mapping with its keys in the order a schema states them.
fn sorted(value: Value) -> Value {
    let Value::Object(map) = value else {
        return value;
    };
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    let mut out = serde_json::Map::new();
    for key in keys {
        out.insert(key.clone(), map[key].clone());
    }
    Value::Object(out)
}

/// What one declared field of the snapshot says about itself.
///
/// The bounds `RuntimeConstants::validate` enforces are put back onto the
/// annotation, so a caller checking an override has the whole of what the field
/// accepts in one object rather than a type and a list of limits beside it.
fn field_info(spec: &'static FieldSpec, default: Value) -> PyFieldInfo {
    let number = |value: f64| -> String {
        if spec.json_type == "integer" && value.fract() == 0.0 {
            format!("{}", value as i64)
        } else {
            format!("{value:?}")
        }
    };
    let mut metadata = Vec::new();
    if let Some(bound) = spec.exclusive_minimum {
        metadata.push(format!("Gt({})", number(bound)));
    }
    if let Some(bound) = spec.minimum {
        metadata.push(format!("Ge({})", number(bound)));
    }
    if let Some(bound) = spec.maximum {
        metadata.push(format!("Le({})", number(bound)));
    }
    if let Some(length) = spec.min_length {
        metadata.push(format!("MinLen({length})"));
    }
    let stated = spec.states_default.then(|| {
        crate::model_meta::python_literal(&default, spec.annotation.starts_with("tuple["))
    });
    PyFieldInfo::stated(
        "protocore.contracts.runtime_constants",
        spec.annotation,
        (!spec.description.is_empty()).then_some(spec.description),
        stated,
        metadata,
        // Every field of the snapshot has a value without a caller naming one,
        // so none is ever required.
        false,
    )
}

#[pyclass(
    frozen,
    subclass,
    name = "RuntimeConstants",
    module = "protocore.contracts.runtime_constants"
)]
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
        py_to_value(&crate::compat::read_document(obj)?)?
    } else {
        py_to_value(obj)?
    };
    serde_json::from_value(value)
        .map_err(|e| pydantic_validation_error(obj.py(), "RuntimeConstants", &e.to_string()))
}

/// Hand a snapshot back as the native class.
pub(crate) fn wrap_snapshot(py: Python<'_>, inner: RuntimeConstants) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyRuntimeConstants {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// The snapshot object a holder reads back, given what it was handed.
///
/// A caller that hands over a snapshot reads that same object back, however
/// many times it asks. Anything else was read into a value, and the value is
/// answered with a snapshot built once and held, so two reads still agree.
/// A snapshot is frozen, so holding one beside the value read out of it cannot
/// let the two come apart.
pub(crate) fn held_snapshot(
    py: Python<'_>,
    handed: Option<&Bound<'_, PyAny>>,
    inner: &RuntimeConstants,
) -> PyResult<Py<PyAny>> {
    if let Some(obj) = handed
        && obj.cast::<PyRuntimeConstants>().is_ok()
    {
        return Ok(obj.clone().unbind());
    }
    wrap_snapshot(py, inner.clone())
}

crate::model_class_text!(PyRuntimeConstants, "RuntimeConstants");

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
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }

    /// One field's value, as the type the field declares.
    ///
    /// A snapshot is read field by field and a field's declaration is what
    /// says what comes back, so a setting the reference types as a tuple of
    /// names comes back as a tuple here too — which is what lets a caller use
    /// one as a key or hand it on unchanged.
    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let dump = dump_value(&self.inner)?;
        let Some(value) = dump.get(name) else {
            return Err(pyo3::exceptions::PyAttributeError::new_err(
                name.to_string(),
            ));
        };
        let read = json_to_py(py, value)?;
        crate::model_meta::as_declared_field(py, read, "RuntimeConstants", name)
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
        Ok(payload.as_bytes().iter().fold(0isize, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(*b as isize)
        }))
    }

    /// The declared fields, in declaration order. A name absent from here is a
    /// name the snapshot does not carry, and a producer sending it is refused.
    #[classattr]
    fn model_fields(py: Python<'_>) -> PyResult<Py<PyDict>> {
        let defaults = dump_value(&RuntimeConstants::default())?;
        let out = PyDict::new(py);
        for spec in FIELDS.iter() {
            let default = defaults.get(spec.name).cloned().unwrap_or(Value::Null);
            out.set_item(spec.name, Py::new(py, field_info(spec, default))?)?;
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
        let mut referenced: Vec<&str> = Vec::new();
        for spec in FIELDS.iter() {
            let mut property = serde_json::Map::new();
            property.insert("type".into(), Value::String(spec.json_type.to_string()));
            if spec.item_type.is_some() {
                let mut items = serde_json::Map::new();
                match element_model(spec.annotation) {
                    // A field holding other models names them; a reference is
                    // what a schema says instead of writing them out again.
                    Some(name) => {
                        referenced.push(name);
                        items.insert("$ref".into(), Value::String(format!("#/$defs/{name}")));
                    }
                    None => {
                        let item = spec.item_type.unwrap_or("string");
                        items.insert("type".into(), Value::String(item.to_string()));
                    }
                }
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
            // A bound is written out as the kind of number the field stated
            // it with: a whole number written as a fraction reads as a
            // different kind of limit.
            for (keyword, written) in spec.bounds.iter() {
                if let Ok(number) = serde_json::from_str::<Value>(written) {
                    property.insert((*keyword).into(), number);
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
            if spec.states_default
                && let Some(default) = defaults.get(spec.name)
            {
                property.insert("default".into(), default.clone());
            }
            property.insert("title".into(), Value::String(titled(spec.name)));
            properties.insert(spec.name.to_string(), sorted(Value::Object(property)));
        }
        let mut schema = serde_json::Map::new();
        if !referenced.is_empty() {
            let defs = crate::model_meta::definitions_for(&referenced)?;
            schema.insert("$defs".into(), Value::Object(defs));
        }
        schema.insert("additionalProperties".into(), Value::Bool(false));
        schema.insert("description".into(), Value::String(DESCRIPTION.to_string()));
        schema.insert("properties".into(), Value::Object(properties));
        schema.insert(
            "title".into(),
            Value::String("RuntimeConstants".to_string()),
        );
        schema.insert("type".into(), Value::String("object".to_string()));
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
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_stated(
            py,
            &slf.inner,
            &RuntimeConstants::default(),
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json_stated(
            &slf.inner,
            &RuntimeConstants::default(),
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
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
        Ok(Py::new(
            py,
            Self {
                inner,
                given: self.given.with(update)?,
            },
        )?
        .into_any())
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
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: RuntimeConstants = load_json(text)
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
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
