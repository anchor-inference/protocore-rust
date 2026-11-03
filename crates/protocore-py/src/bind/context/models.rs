// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Crossing between the facade's model objects and the crate's values.
//!
//! The types area's classes keep their crate value private, so a model is
//! read here through its JSON dump and built back with `model_validate`. A
//! message the crate hands back unchanged (`Arc::ptr_eq` with the one it was
//! given) is answered with the caller's own object, as the reference returns
//! the same object for an untouched message.

use std::sync::Arc;

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use serde::Serialize;
use serde_json::Value;

use protocore::contracts::types::{ContractModel, Message};
use protocore::ports::PortError;

use crate::bind::leaves::facade_attr;
use crate::types::pydantic::{json_to_py, py_to_value};

const TYPES: &str = "protocore.contracts.types";

/// `obj.model_dump(mode="json")` as a JSON value.
fn dump(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    let py = obj.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("mode", "json")?;
    let dumped = obj.call_method("model_dump", (), Some(&kwargs))?;
    py_to_value(&dumped)
}

/// The crate's value of a facade model object.
pub(crate) fn core_of<T: ContractModel>(obj: &Bound<'_, PyAny>, what: &str) -> PyResult<T> {
    if !obj.hasattr("model_dump")? {
        return Err(PyTypeError::new_err(format!(
            "expected a {what}, got {}",
            obj.get_type().name()?
        )));
    }
    T::from_json(dump(obj)?).map_err(|e| PyTypeError::new_err(format!("not a {what}: {e}")))
}

/// The facade's `class_name` of `module` built from the crate's value.
pub(crate) fn py_model<T: Serialize>(
    py: Python<'_>,
    module: &str,
    class_name: &str,
    value: &T,
) -> PyResult<Py<PyAny>> {
    let json = serde_json::to_value(value)
        .map_err(|e| PyTypeError::new_err(format!("{class_name} does not serialise: {e}")))?;
    let class = facade_attr(py, module, class_name)?;
    Ok(class
        .call_method1("model_validate", (json_to_py(py, &json)?,))?
        .unbind())
}

/// The facade's `class_name` of `protocore.contracts.types` built from the
/// crate's value.
pub(crate) fn py_of<T: Serialize>(
    py: Python<'_>,
    class_name: &str,
    value: &T,
) -> PyResult<Py<PyAny>> {
    py_model(py, TYPES, class_name, value)
}

/// A history the crate can read, beside the caller's objects.
pub(crate) struct History<'py> {
    pub objects: Vec<Bound<'py, PyAny>>,
    pub messages: Vec<Arc<Message>>,
}

impl<'py> History<'py> {
    pub(crate) fn read(history: &Bound<'py, PyAny>) -> PyResult<Self> {
        let mut objects = Vec::new();
        let mut messages = Vec::new();
        for item in history.try_iter()? {
            let item = item?;
            messages.push(Arc::new(core_of::<Message>(&item, "Message")?));
            objects.push(item);
        }
        Ok(Self { objects, messages })
    }

    /// The caller's object for an unchanged message, a new one otherwise.
    pub(crate) fn answer(
        &self,
        py: Python<'py>,
        view: &[Arc<Message>],
    ) -> PyResult<Vec<Py<PyAny>>> {
        let at: std::collections::HashMap<*const Message, usize> = self
            .messages
            .iter()
            .enumerate()
            .map(|(i, m)| (Arc::as_ptr(m), i))
            .collect();
        view.iter()
            .map(|message| match at.get(&Arc::as_ptr(message)).copied() {
                Some(at) => Ok(self.objects[at].clone().unbind()),
                None => py_of(py, "Message", message.as_ref()),
            })
            .collect()
    }
}

/// A template provider of the host as the crate's render callback: the
/// first error the provider raises is kept and raised again once the crate
/// has unwound.
pub(crate) struct HostRender<'py> {
    prompts: Bound<'py, PyAny>,
    pub raised: Option<PyErr>,
}

impl<'py> HostRender<'py> {
    pub(crate) fn new(prompts: Bound<'py, PyAny>) -> Self {
        Self {
            prompts,
            raised: None,
        }
    }

    pub(crate) fn render(
        &mut self,
        name: &str,
        context: &serde_json::Map<String, Value>,
    ) -> Result<String, PortError> {
        let py = self.prompts.py();
        let answer = json_to_py(py, &Value::Object(context.clone())).and_then(|ctx| {
            let rendered = self.prompts.call_method1("render", (name, ctx))?;
            Ok(rendered.cast::<PyString>()?.to_str()?.to_string())
        });
        answer.map_err(|error| {
            let message = error.to_string();
            self.raised.get_or_insert(error);
            PortError::exception(["builtins.Exception", "builtins.BaseException"], message)
        })
    }

    /// The provider's own error when it raised, the crate's otherwise.
    pub(crate) fn error(self, error: PortError) -> PyErr {
        self.raised
            .unwrap_or_else(|| pyo3::exceptions::PyRuntimeError::new_err(error.to_string()))
    }
}
