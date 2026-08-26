// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::llm::{
    CacheBreakpoint, LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage,
    LLMStreamEvent, ProviderDelta, ProviderDeltaKind,
};

use crate::compat::register_submodule;
use crate::frozen_py_model;

frozen_py_model!(PyLLMObservabilityContext, "LLMObservabilityContext", "protocore.contracts.llm", LLMObservabilityContext);
frozen_py_model!(PyLLMRequest, "LLMRequest", "protocore.contracts.llm", LLMRequest);
frozen_py_model!(PyLLMResponseUsage, "LLMResponseUsage", "protocore.contracts.llm", LLMResponseUsage);
frozen_py_model!(PyLLMStreamEvent, "LLMStreamEvent", "protocore.contracts.llm", LLMStreamEvent);
frozen_py_model!(PyProviderDelta, "ProviderDelta", "protocore.contracts.llm", ProviderDelta);
frozen_py_model!(PyLLMResponse, "LLMResponse", "protocore.contracts.llm", LLMResponse);
frozen_py_model!(PyCacheBreakpoint, "CacheBreakpoint", "protocore.contracts.llm", CacheBreakpoint);

#[pyclass(frozen, name = "ProviderDeltaKind", module = "protocore.contracts.llm")]
#[derive(Clone, Copy)]
struct PyProviderDeltaKind {
    inner: ProviderDeltaKind,
}

#[pymethods]
impl PyProviderDeltaKind {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let s: String = value.extract()?;
        let inner = ProviderDeltaKind::parse(&s).map_err(pyo3::exceptions::PyValueError::new_err)?;
        let cls = py
            .import("protocore._native.contracts.llm")?
            .getattr("ProviderDeltaKind")?;
        Ok(cls.getattr(inner.as_str())?.cast::<Self>()?.clone().unbind())
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }
    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }
    fn __hash__(&self) -> isize {
        self.inner.as_str().as_bytes().iter().fold(0isize, |h, b| {
            h.wrapping_mul(31).wrapping_add(*b as isize)
        })
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.inner.as_str() == s);
        }
        Ok(false)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = register_submodule(parent, "llm", "protocore._native.contracts.llm")?;
    m.add_class::<PyLLMObservabilityContext>()?;
    m.add_class::<PyLLMRequest>()?;
    m.add_class::<PyLLMResponseUsage>()?;
    m.add_class::<PyLLMStreamEvent>()?;
    m.add_class::<PyProviderDeltaKind>()?;
    m.add_class::<PyProviderDelta>()?;
    m.add_class::<PyLLMResponse>()?;
    m.add_class::<PyCacheBreakpoint>()?;
    let cls = m.getattr("ProviderDeltaKind")?;
    for k in ProviderDeltaKind::ALL {
        cls.setattr(k.as_str(), Py::new(py, PyProviderDeltaKind { inner: k })?)?;
    }
    Ok(())
}
