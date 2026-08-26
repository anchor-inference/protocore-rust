// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};
use serde_json::Value;

use protocore::contracts::RuntimeConstants;

use crate::compat::{
    dump_json, dump_value, json_to_py, load_json, py_to_value, pydantic_validation_error,
};

#[pyclass(frozen, name = "RuntimeConstants", module = "protocore.contracts.runtime_constants")]
#[derive(Clone)]
struct PyRuntimeConstants {
    inner: RuntimeConstants,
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
        Ok(Self { inner })
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let dump = dump_value(&self.inner)?;
        match dump.get(name) {
            Some(v) => json_to_py(py, v),
            None => Err(pyo3::exceptions::PyAttributeError::new_err(name.to_string())),
        }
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

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }

    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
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
        Ok(Py::new(cls.py(), Self { inner })?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: RuntimeConstants = load_json(text)
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(cls.py(), "RuntimeConstants", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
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
