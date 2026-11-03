// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.tests_support.runtime.build_in_memory_runtime`: every
//! in-memory adapter and a fixed constants snapshot, in one
//! `InMemoryRuntime` (the pin's field-only dataclass, copied by the facade).

use pyo3::prelude::*;
use pyo3::types::PyDict;

const RUNTIME: &str = "protocore.tests_support.runtime";
const ADAPTERS: &str = "protocore.tests_support.adapters";

/// The bundle's adapters: field name and class, in field order.
const ADAPTER_FIELDS: [(&str, &str); 11] = [
    ("llm", "InMemoryLLMProvider"),
    ("blob", "InMemoryBlobStore"),
    ("search", "InMemorySearchIndex"),
    ("skills", "InMemorySkillStore"),
    ("agents", "InMemoryAgentDispatch"),
    ("sessions", "InMemorySessionStore"),
    ("runs", "InMemoryRunStore"),
    ("events", "InMemoryEventStream"),
    ("hooks", "InMemoryHookManager"),
    ("todos", "InMemoryTodoStorage"),
    ("tools", "InMemoryToolRegistry"),
];

/// The tenant of a runtime built without one.
pub(crate) const DEFAULT_TENANT: &str = "test-tenant";

#[pyfunction]
#[pyo3(signature = (*, tenant_id = DEFAULT_TENANT.to_owned(), rc_overrides = None))]
fn build_in_memory_runtime<'py>(
    py: Python<'py>,
    tenant_id: String,
    rc_overrides: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let overrides = match rc_overrides {
        Some(o) if o.is_truthy()? => o.cast_into::<PyDict>()?,
        _ => PyDict::new(py),
    };
    let constants = py.import("protocore.runtime.runtime_constants")?;
    let rc = constants
        .getattr("default_runtime_constants")?
        .call((), Some(&overrides))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tenant_id", tenant_id)?;
    kwargs.set_item("rc", &rc)?;
    kwargs.set_item(
        "rc_provider",
        constants
            .getattr("StaticRuntimeConstantsProvider")?
            .call1((&rc,))?,
    )?;
    kwargs.set_item(
        "event_bus",
        py.import("protocore.events")?
            .getattr("EventBus")?
            .call0()?,
    )?;
    let adapters = py.import(ADAPTERS)?;
    for (field, class) in ADAPTER_FIELDS {
        kwargs.set_item(field, adapters.getattr(class)?.call0()?)?;
    }
    py.import(RUNTIME)?
        .getattr("InMemoryRuntime")?
        .call((), Some(&kwargs))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    crate::surface::namespace::publish(
        m,
        RUNTIME,
        "build_in_memory_runtime",
        wrap_pyfunction!(build_in_memory_runtime, m)?.into_any(),
    )
}
