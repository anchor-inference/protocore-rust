// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.llm`: the provider contract's data models.
//!
//! `ProviderFailure`, `LLMObservabilityContext`, `LLMResponseUsage`,
//! `LLMStreamEvent` and `ProviderDelta` are the crate's types
//! (`protocore::contracts::llm`) under the model base: construction and
//! validation by the crate's lax reading and checks, the catalog's
//! declarations, enumeration fields read back as the facade's members. The
//! three reason sets are frozensets of the facade's `ProviderFailureReason`,
//! built on first access from the crate's lists. The exceptions and the
//! enumerations stay the facade's Python classes.

use protocore::contracts::llm::{
    LLMObservabilityContext, LLMResponseUsage, LLMStreamEvent, PERMANENT_FAILURE_REASONS,
    PROVIDER_ADVANCE_REASONS, ProviderDelta, ProviderFailure, ProviderFailureReason,
    SURFACE_INDEPENDENT_FAILURE_REASONS,
};
use protocore::contracts::types::ContractModel;
use pyo3::prelude::*;
use pyo3::types::PyFrozenSet;

use crate::bind::leaves::{facade_attr, publish_lazy};
use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.llm";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyProviderFailure,
    "ProviderFailure",
    "protocore.contracts.llm",
    ProviderFailure,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyProviderFailure, "ProviderFailure");
crate::model_pydantic_schema!(PyProviderFailure);

frozen_py_model!(
    PyLLMObservabilityContext,
    "LLMObservabilityContext",
    "protocore.contracts.llm",
    LLMObservabilityContext,
    interned = [],
    host = [],
);
crate::model_class_meta!(PyLLMObservabilityContext, "LLMObservabilityContext");
crate::model_pydantic_schema!(PyLLMObservabilityContext);

#[pymethods]
impl PyLLMObservabilityContext {
    /// The key to route this request's prompt cache by, or `None` for none.
    fn routing_key(&self) -> Option<String> {
        self.inner.routing_key().map(str::to_string)
    }
}

frozen_py_model!(
    PyLLMResponseUsage,
    "LLMResponseUsage",
    "protocore.contracts.llm",
    LLMResponseUsage,
    interned = [],
    host = [],
);
crate::model_class_meta!(PyLLMResponseUsage, "LLMResponseUsage");
crate::model_pydantic_schema!(PyLLMResponseUsage);

frozen_py_model!(
    PyLLMStreamEvent,
    "LLMStreamEvent",
    "protocore.contracts.llm",
    LLMStreamEvent,
    interned = [],
    host = [],
);
crate::model_class_meta!(PyLLMStreamEvent, "LLMStreamEvent");
crate::model_pydantic_schema!(PyLLMStreamEvent);

frozen_py_model!(
    PyProviderDelta,
    "ProviderDelta",
    "protocore.contracts.llm",
    ProviderDelta,
    interned = [],
    host = [],
);
crate::model_class_meta!(PyProviderDelta, "ProviderDelta");
crate::model_pydantic_schema!(PyProviderDelta);

fn reasons(py: Python<'_>, listed: &[ProviderFailureReason]) -> PyResult<Py<PyAny>> {
    let class = facade_attr(py, MODULE, "ProviderFailureReason")?;
    let members: Vec<Bound<'_, PyAny>> = listed
        .iter()
        .map(|reason| class.call1((reason.as_str(),)))
        .collect::<PyResult<_>>()?;
    Ok(PyFrozenSet::new(py, &members)?.into_any().unbind())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "PROVIDER_ADVANCE_REASONS" => Some(reasons(py, PROVIDER_ADVANCE_REASONS)?),
        "PERMANENT_FAILURE_REASONS" => Some(reasons(py, PERMANENT_FAILURE_REASONS)?),
        "SURFACE_INDEPENDENT_FAILURE_REASONS" => {
            Some(reasons(py, SURFACE_INDEPENDENT_FAILURE_REASONS)?)
        }
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyProviderFailure>()?;
    ns.add_class::<PyLLMObservabilityContext>()?;
    ns.add_class::<PyLLMResponseUsage>()?;
    ns.add_class::<PyLLMStreamEvent>()?;
    ns.add_class::<PyProviderDelta>()?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
