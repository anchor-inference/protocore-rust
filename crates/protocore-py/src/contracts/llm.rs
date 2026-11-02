// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};

use protocore::contracts::llm::{
    CacheBreakpoint, LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage,
    LLMStreamEvent, ProviderDelta,
};

use crate::compat::{
    GivenFields, dump_json, dump_value, frozen_error, json_to_py, kwargs_to_value, load_json,
    load_value, py_to_value, pydantic_validation_error, register_submodule,
};
use crate::contracts::types::{
    message_from_py, message_to_py, tool_definition_from_py, wrap_tool_definition,
};
use crate::frozen_py_model;

frozen_py_model!(
    PyLLMResponseUsage,
    "LLMResponseUsage",
    "protocore.contracts.llm",
    LLMResponseUsage
);
frozen_py_model!(
    PyLLMStreamEvent,
    "LLMStreamEvent",
    "protocore.contracts.llm",
    LLMStreamEvent
);
frozen_py_model!(
    PyProviderDelta,
    "ProviderDelta",
    "protocore.contracts.llm",
    ProviderDelta,
    interned = [("kind", "protocore.contracts.llm", "ProviderDeltaKind")]
);
// Hand-written rather than macro-generated: the generic wrapper answers every
// attribute out of the dumped form, which would hand `message` back as a plain
// mapping instead of the model a caller is entitled to reach through.
#[pyclass(
    frozen,
    subclass,
    name = "LLMResponse",
    module = "protocore.contracts.llm"
)]
#[derive(Clone)]
pub(crate) struct PyLLMResponse {
    pub(crate) inner: LLMResponse,
    given: GivenFields,
}

#[pymethods]
impl PyLLMResponse {
    /// Two of these are equal when their content is, the way the reference
    /// compares a record rather than an address.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(crate::compat::dump_value(&self.inner)? == crate::compat::dump_value(&own.get().inner)?)
    }

    /// Hash the same content the comparison reads, so an equal one lands
    /// where its equal does.
    fn __hash__(&self) -> PyResult<isize> {
        Ok(crate::compat::dump_json(&self.inner)?
            .as_bytes()
            .iter()
            .fold(0isize, |acc, b| {
                acc.wrapping_mul(31).wrapping_add(*b as isize)
            }))
    }

    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: LLMResponse = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| pydantic_validation_error(py, "LLMResponse", &e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(crate::compat::frozen_error(py, "LLMResponse"))
    }

    #[getter]
    fn message(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::contracts::types::message_to_py(py, self.inner.message.clone())
    }

    #[getter]
    fn stop_reason(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::contracts::types::intern_stop_reason(py, self.inner.stop_reason)
    }

    #[getter]
    fn usage(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(Py::new(
            py,
            PyLLMResponseUsage {
                inner: self.inner.usage.clone(),
                given: GivenFields::unrecorded(),
            },
        )?
        .into_any())
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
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
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: LLMResponse = load_value(crate::compat::py_to_value(&obj)?)
            .map_err(|e| pydantic_validation_error(cls.py(), "LLMResponse", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
}
frozen_py_model!(
    PyCacheBreakpoint,
    "CacheBreakpoint",
    "protocore.contracts.llm",
    CacheBreakpoint
);

/// Non-secret provider-call correlation metadata.
///
/// Written by hand rather than by the shared frozen-model helper because a
/// caller compares one of these by value — a request's context is asserted
/// against the context that was handed in — and because a request has to give
/// this back as itself, not as a plain mapping.
#[pyclass(
    frozen,
    subclass,
    name = "LLMObservabilityContext",
    module = "protocore.contracts.llm"
)]
#[derive(Clone)]
pub(crate) struct PyLLMObservabilityContext {
    pub(crate) inner: LLMObservabilityContext,
    given: GivenFields,
}

#[pymethods]
impl PyLLMObservabilityContext {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: LLMObservabilityContext = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| pydantic_validation_error(py, "LLMObservabilityContext", &e))?;
        Ok(Self {
            inner,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "LLMObservabilityContext"))
    }

    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let dump = dump_value(&self.inner)?;
        match dump.get(name) {
            Some(v) => json_to_py(py, v),
            None => Err(PyAttributeError::new_err(name.to_string())),
        }
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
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
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: LLMObservabilityContext = load_value(py_to_value(&obj)?)
            .map_err(|e| pydantic_validation_error(cls.py(), "LLMObservabilityContext", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> PyResult<isize> {
        let payload = dump_json(&self.inner)?;
        Ok(payload.as_bytes().iter().fold(0isize, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(*b as isize)
        }))
    }
}

pub(crate) fn observability_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LLMObservabilityContext> {
    if let Ok(own) = obj.cast::<PyLLMObservabilityContext>() {
        return Ok(own.get().inner.clone());
    }
    load_value(py_to_value(obj)?)
        .map_err(|e| pydantic_validation_error(obj.py(), "LLMObservabilityContext", &e))
}

/// One inference request: a tool-using turn or a structured completion.
///
/// Hand-written for the same reason as the context above — the collections it
/// carries are read back as the native conversation types, not as mappings, so
/// a caller can estimate a prompt from a recorded request.
#[pyclass(
    frozen,
    subclass,
    name = "LLMRequest",
    module = "protocore.contracts.llm"
)]
#[derive(Clone)]
pub(crate) struct PyLLMRequest {
    pub(crate) inner: LLMRequest,
    given: GivenFields,
    /// The extras exactly as the caller passed them.
    ///
    /// The field is untyped at the wire, and an adapter forwards a key it does
    /// not recognise verbatim, so a value in it may be any object at all — a
    /// list of cache placements, say. Reconstructing it from the stored JSON
    /// would hand a reader plain mappings where it put models, so the caller's
    /// own mapping is kept and returned as it was.
    raw_extra: Option<std::sync::Arc<Py<PyAny>>>,
}

#[pymethods]
impl PyLLMRequest {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: LLMRequest = load_value(kwargs_to_value(kwargs)?)
            .map_err(|e| pydantic_validation_error(py, "LLMRequest", &e))?;
        let raw_extra = kwargs
            .and_then(|kwargs| kwargs.get_item("extra").ok().flatten())
            .filter(|value| !value.is_none())
            .map(|value| std::sync::Arc::new(value.unbind()));
        Ok(Self {
            inner,
            raw_extra,
            given: GivenFields::from_kwargs(kwargs)?,
        })
    }

    #[getter]
    fn model(&self) -> String {
        self.inner.model.clone()
    }

    #[getter]
    fn messages(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .messages
            .iter()
            .map(|m| message_to_py(py, m.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }

    #[getter]
    fn tools(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .tools
            .iter()
            .map(|t| Ok(wrap_tool_definition(py, t.clone())?.into_any()))
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }

    #[getter]
    fn max_tokens(&self) -> i64 {
        self.inner.max_tokens
    }

    #[getter]
    fn temperature(&self) -> f64 {
        self.inner.temperature
    }

    #[getter]
    fn extra(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.raw_extra.as_ref() {
            Some(raw) => Ok(raw.bind(py).clone().unbind()),
            None => json_to_py(py, &dump_value(&self.inner.extra)?),
        }
    }

    #[getter]
    fn observability(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.inner.observability.as_ref() {
            None => Ok(py.None()),
            Some(inner) => Ok(Py::new(
                py,
                PyLLMObservabilityContext {
                    inner: inner.clone(),
                    given: GivenFields::unrecorded(),
                },
            )?
            .into_any()),
        }
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "LLMRequest"))
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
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
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: LLMRequest = load_value(py_to_value(&obj)?)
            .map_err(|e| pydantic_validation_error(cls.py(), "LLMRequest", &e))?;
        let raw_extra = obj
            .get_item("extra")
            .ok()
            .filter(|value| !value.is_none())
            .map(|value| std::sync::Arc::new(value.unbind()));
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                raw_extra,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }

    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let inner: LLMRequest =
            load_json(text).map_err(|e| pydantic_validation_error(py, "LLMRequest", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Py::new(
            py,
            Self {
                inner,
                raw_extra: None,
                given,
            },
        )
    }

    /// A request with named fields replaced.
    ///
    /// An update that supplies extras keeps them as the objects the caller
    /// passed, the way the constructor does: the field is untyped at the wire
    /// and an adapter forwards what it does not recognise verbatim.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut payload = dump_value(&self.inner)?;
        let mut raw_extra = self.raw_extra.clone();
        if let Some(update) = update {
            let map = payload.as_object_mut().ok_or_else(|| {
                pydantic_validation_error(py, "LLMRequest", "model is not an object")
            })?;
            for (key, value) in update.iter() {
                let name: String = key.extract()?;
                if name == "extra" {
                    raw_extra = if value.is_none() {
                        None
                    } else {
                        Some(std::sync::Arc::new(value.clone().unbind()))
                    };
                }
                map.insert(name, py_to_value(&value)?);
            }
        }
        let inner: LLMRequest =
            load_value(payload).map_err(|e| pydantic_validation_error(py, "LLMRequest", &e))?;
        Py::new(
            py,
            Self {
                inner,
                raw_extra,
                given: self.given.with(update)?,
            },
        )
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }
}

/// Read a request off whatever the caller passed.
pub(crate) fn request_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LLMRequest> {
    if let Ok(own) = obj.cast::<PyLLMRequest>() {
        return Ok(own.get().inner.clone());
    }
    let mut request: LLMRequest = load_value(py_to_value(obj)?)
        .map_err(|e| pydantic_validation_error(obj.py(), "LLMRequest", &e))?;
    // A host may hand over its own message and tool objects; take them through
    // the same readers the native classes use rather than trusting the mapping
    // walk to have kept their shape.
    if let Ok(messages) = obj.getattr("messages") {
        let mut read = Vec::new();
        for item in messages.try_iter()? {
            read.push(message_from_py(&item?)?);
        }
        request.messages = read;
    }
    if let Ok(tools) = obj.getattr("tools") {
        let mut read = Vec::new();
        for item in tools.try_iter()? {
            read.push(tool_definition_from_py(&item?)?);
        }
        request.tools = read;
    }
    Ok(request)
}

/// Hand a request back as the native class.
pub(crate) fn request_to_py(py: Python<'_>, request: LLMRequest) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyLLMRequest {
            inner: request,
            raw_extra: None,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// Hand a response back as the native class.
pub(crate) fn response_to_py(py: Python<'_>, response: LLMResponse) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyLLMResponse {
            inner: response,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// Hand a stream event back as the native class.
pub(crate) fn stream_event_to_py(py: Python<'_>, event: LLMStreamEvent) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyLLMStreamEvent {
            inner: event,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// Read a response off whatever a provider returned.
pub(crate) fn response_from_py(obj: &Bound<'_, PyAny>) -> PyResult<LLMResponse> {
    if let Ok(own) = obj.cast::<PyLLMResponse>() {
        return Ok(own.get().inner.clone());
    }
    load_value(py_to_value(obj)?)
        .map_err(|e| pydantic_validation_error(obj.py(), "LLMResponse", &e))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "llm", "protocore._native.contracts.llm")?;
    m.add_class::<PyLLMObservabilityContext>()?;
    m.add_class::<PyLLMRequest>()?;
    m.add_class::<PyLLMResponseUsage>()?;
    m.add_class::<PyLLMStreamEvent>()?;
    m.add_class::<PyProviderDelta>()?;
    m.add_class::<PyLLMResponse>()?;
    m.add_class::<PyCacheBreakpoint>()?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyLLMObservabilityContext, "LLMObservabilityContext");
crate::model_class_copy!(
    PyLLMObservabilityContext,
    "LLMObservabilityContext",
    LLMObservabilityContext
);
crate::model_class_validate_json!(
    PyLLMObservabilityContext,
    "LLMObservabilityContext",
    LLMObservabilityContext
);
crate::model_class_meta!(PyLLMRequest, "LLMRequest");
crate::model_class_meta!(PyLLMResponse, "LLMResponse");
crate::model_class_copy!(PyLLMResponse, "LLMResponse", LLMResponse);
crate::model_class_validate_json!(PyLLMResponse, "LLMResponse", LLMResponse);
crate::model_class_meta!(PyLLMResponseUsage, "LLMResponseUsage");
crate::model_class_copy!(PyLLMResponseUsage, "LLMResponseUsage", LLMResponseUsage);
crate::model_class_validate_json!(PyLLMResponseUsage, "LLMResponseUsage", LLMResponseUsage);
crate::model_class_meta!(PyLLMStreamEvent, "LLMStreamEvent");
crate::model_class_copy!(PyLLMStreamEvent, "LLMStreamEvent", LLMStreamEvent);
crate::model_class_validate_json!(PyLLMStreamEvent, "LLMStreamEvent", LLMStreamEvent);
crate::model_class_meta!(PyProviderDelta, "ProviderDelta");
crate::model_class_copy!(PyProviderDelta, "ProviderDelta", ProviderDelta);
crate::model_class_validate_json!(PyProviderDelta, "ProviderDelta", ProviderDelta);
