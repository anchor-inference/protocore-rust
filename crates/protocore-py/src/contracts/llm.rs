// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::llm::{
    CacheBreakpoint, LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage,
    LLMStreamEvent, ProviderDelta,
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
