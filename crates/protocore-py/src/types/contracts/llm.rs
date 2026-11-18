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
    LLMObservabilityContext, LLMRequest, LLMResponse, LLMResponseUsage, LLMStreamEvent,
    PERMANENT_FAILURE_REASONS, PROVIDER_ADVANCE_REASONS, ProviderDelta, ProviderFailure,
    ProviderFailureReason, SURFACE_INDEPENDENT_FAILURE_REASONS, VisionSupport,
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

frozen_py_model!(
    PyLLMRequest,
    "LLMRequest",
    "protocore.contracts.llm",
    LLMRequest,
    interned = [],
    host = [],
    validate = checked,
    // A request reads back the caller's own messages and tools, and the
    // objects its provider-neutral keys hold (a list of `CacheBreakpoint`).
    mirror = ["messages", "tools", "extra"],
);
crate::model_class_meta!(PyLLMRequest, "LLMRequest");
crate::model_pydantic_schema!(PyLLMRequest);

/// The `LLMRequest` the constructor would make of `kwargs` - the keywords
/// `LLMRequest(...)` is called with, holding the caller's own messages and
/// tools - over `request`, the value native code built from the same
/// objects. Nothing is read again or copied: the request's messages are the
/// allocations the caller's messages hold, and its record of what was
/// supplied holds the records those messages keep, written out only when a
/// reader asks for it.
///
/// Every message of `kwargs` is an instance of `Message`, which Pydantic
/// takes for the field as it is, unvalidated; the tools are checked as the
/// model checks them.
/// The crate's `LLMStreamEvent` an instance of the class itself holds, read
/// without a dump (`None` for any other object; the caller dumps it).
pub(crate) fn plain_stream_event(obj: &Bound<'_, PyAny>) -> Option<LLMStreamEvent> {
    PyLLMStreamEvent::plain_inner(obj).map(|inner| (*inner).clone())
}

/// The crate's `ProviderDelta` an instance of the class itself holds, read
/// without a dump (`None` for any other object; the caller dumps it).
pub(crate) fn plain_provider_delta(obj: &Bound<'_, PyAny>) -> Option<ProviderDelta> {
    PyProviderDelta::plain_inner(obj).map(|inner| (*inner).clone())
}

pub(crate) fn llm_request_from_native(
    py: Python<'_>,
    request: LLMRequest,
    kwargs: &Bound<'_, pyo3::types::PyDict>,
) -> PyResult<Py<PyAny>> {
    use crate::types::pydantic::{GivenFields, LaterField};
    request
        .tools
        .iter()
        .try_for_each(protocore::contracts::types::ContractModel::validate)
        .map_err(|e| crate::types::pydantic::pydantic_validation_error(py, "LLMRequest", &e))?;
    let mut fields = Vec::with_capacity(kwargs.len());
    for (key, value) in kwargs.iter() {
        let name = key.str()?.to_string_lossy().into_owned();
        let models = match name.as_str() {
            "messages" => value
                .try_iter()?
                .map(|message| Ok(crate::types::contracts::types::message_given(&message?)))
                .collect::<PyResult<Option<Vec<GivenFields>>>>()?,
            _ => None,
        };
        fields.push((
            name,
            match models {
                Some(models) => LaterField::Models(models),
                // A message that does not answer with a record of its own
                // (a subclass, one that holds an object): read at once.
                None => LaterField::Shaped(GivenFields::shape_of(&value)?),
            },
        ));
    }
    let given = GivenFields::of_keywords_later(fields);
    Ok(
        PyLLMRequest::from_native(py, std::sync::Arc::new(request), kwargs, given, false)?
            .into_any(),
    )
}

/// Whether `class` is the extension's own `LLMRequest`.
pub(crate) fn is_llm_request_class(class: &Bound<'_, PyAny>) -> bool {
    class.is(class.py().get_type::<PyLLMRequest>())
}

/// An `LLMRequest` over `request` itself, as native code built it: the
/// mirrored fields read back the objects of `kwargs`, `given` is its record
/// of supplied fields.
pub(crate) fn llm_request_over(
    py: Python<'_>,
    request: std::sync::Arc<LLMRequest>,
    kwargs: &Bound<'_, pyo3::types::PyDict>,
    given: crate::types::pydantic::GivenFields,
) -> PyResult<Py<PyAny>> {
    Ok(PyLLMRequest::from_native(py, request, kwargs, given, false)?.into_any())
}

frozen_py_model!(
    PyLLMResponse,
    "LLMResponse",
    "protocore.contracts.llm",
    LLMResponse,
    interned = [],
    host = [],
    validate = checked,
    mirror = ["message"],
);
crate::model_class_meta!(PyLLMResponse, "LLMResponse");
crate::model_pydantic_schema!(PyLLMResponse);

frozen_py_model!(
    PyVisionSupport,
    "VisionSupport",
    "protocore.contracts.llm",
    VisionSupport,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyVisionSupport, "VisionSupport");
crate::model_pydantic_schema!(PyVisionSupport);

crate::native_dataclass!(
    PyCacheBreakpoint,
    "CacheBreakpoint",
    "protocore.contracts.llm"
);

/// What `provider` says its model does with images, or "nothing" when it
/// says nothing.
#[pyfunction]
#[pyo3(signature = (provider, model=None))]
fn vision_support_of<'py>(
    provider: &Bound<'py, PyAny>,
    model: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = provider.py();
    let protocol = facade_attr(py, MODULE, "IVisionCapability")?;
    if provider.is_instance(&protocol)? {
        let model = model.unwrap_or_else(|| py.None().into_bound(py));
        return provider.call_method1("vision_support", (model,));
    }
    Ok(PyVisionSupport::wrap(py, VisionSupport::default())?
        .into_bound(py)
        .into_any())
}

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
    ns.add_class::<PyLLMRequest>()?;
    ns.add_class::<PyLLMResponse>()?;
    ns.add_class::<PyVisionSupport>()?;
    ns.add_class::<PyCacheBreakpoint>()?;
    crate::bind::leaves::add_function(&ns, MODULE, wrap_pyfunction!(vision_support_of, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
