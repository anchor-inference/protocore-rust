// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `build_in_memory_runtime` — every adapter a test needs, wired together.
//!
//! A loop test starts here: one call returns the whole bundle, the constants
//! snapshot fixed at construction, and no host dependency anywhere in it.

use std::sync::Mutex;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use crate::compat::register_submodule;

/// One field of the bundle, held as the object the caller reads back.
struct Slot(Mutex<Py<PyAny>>);

impl Slot {
    fn new(value: Py<PyAny>) -> Self {
        Self(Mutex::new(value))
    }

    fn get(&self, py: Python<'_>) -> Py<PyAny> {
        self.0.lock().expect("runtime slot").clone_ref(py)
    }

    fn set(&self, value: Py<PyAny>) {
        *self.0.lock().expect("runtime slot") = value;
    }
}

/// A fully wired in-memory runtime bundle for tests.
///
/// Every adapter is a programmable double and the constants snapshot is fixed
/// at construction.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryRuntime",
    module = "protocore.tests_support.runtime"
)]
pub(crate) struct PyInMemoryRuntime {
    tenant_id: Mutex<String>,
    rc: Slot,
    rc_provider: Slot,
    event_bus: Slot,
    llm: Slot,
    blob: Slot,
    search: Slot,
    skills: Slot,
    agents: Slot,
    sessions: Slot,
    runs: Slot,
    events: Slot,
    hooks: Slot,
    todos: Slot,
    tools: Slot,
}

#[pymethods]
impl PyInMemoryRuntime {
    #[new]
    #[pyo3(signature = (
        tenant_id,
        rc,
        rc_provider,
        event_bus,
        llm,
        blob,
        search,
        skills,
        agents,
        sessions,
        runs,
        events,
        hooks,
        todos,
        tools,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        tenant_id: String,
        rc: Py<PyAny>,
        rc_provider: Py<PyAny>,
        event_bus: Py<PyAny>,
        llm: Py<PyAny>,
        blob: Py<PyAny>,
        search: Py<PyAny>,
        skills: Py<PyAny>,
        agents: Py<PyAny>,
        sessions: Py<PyAny>,
        runs: Py<PyAny>,
        events: Py<PyAny>,
        hooks: Py<PyAny>,
        todos: Py<PyAny>,
        tools: Py<PyAny>,
    ) -> Self {
        Self {
            tenant_id: Mutex::new(tenant_id),
            rc: Slot::new(rc),
            rc_provider: Slot::new(rc_provider),
            event_bus: Slot::new(event_bus),
            llm: Slot::new(llm),
            blob: Slot::new(blob),
            search: Slot::new(search),
            skills: Slot::new(skills),
            agents: Slot::new(agents),
            sessions: Slot::new(sessions),
            runs: Slot::new(runs),
            events: Slot::new(events),
            hooks: Slot::new(hooks),
            todos: Slot::new(todos),
            tools: Slot::new(tools),
        }
    }

    #[getter(tenant_id)]
    fn get_tenant_id(&self) -> String {
        self.tenant_id.lock().expect("runtime slot").clone()
    }

    #[setter(tenant_id)]
    fn put_tenant_id(&self, value: String) {
        *self.tenant_id.lock().expect("runtime slot") = value;
    }

    #[getter(rc)]
    fn get_rc(&self, py: Python<'_>) -> Py<PyAny> {
        self.rc.get(py)
    }

    #[getter(rc_provider)]
    fn get_rc_provider(&self, py: Python<'_>) -> Py<PyAny> {
        self.rc_provider.get(py)
    }

    #[getter(event_bus)]
    fn get_event_bus(&self, py: Python<'_>) -> Py<PyAny> {
        self.event_bus.get(py)
    }

    #[getter(llm)]
    fn get_llm(&self, py: Python<'_>) -> Py<PyAny> {
        self.llm.get(py)
    }

    #[getter(blob)]
    fn get_blob(&self, py: Python<'_>) -> Py<PyAny> {
        self.blob.get(py)
    }

    #[getter(search)]
    fn get_search(&self, py: Python<'_>) -> Py<PyAny> {
        self.search.get(py)
    }

    #[getter(skills)]
    fn get_skills(&self, py: Python<'_>) -> Py<PyAny> {
        self.skills.get(py)
    }

    #[getter(agents)]
    fn get_agents(&self, py: Python<'_>) -> Py<PyAny> {
        self.agents.get(py)
    }

    #[getter(sessions)]
    fn get_sessions(&self, py: Python<'_>) -> Py<PyAny> {
        self.sessions.get(py)
    }

    #[getter(runs)]
    fn get_runs(&self, py: Python<'_>) -> Py<PyAny> {
        self.runs.get(py)
    }

    #[getter(events)]
    fn get_events(&self, py: Python<'_>) -> Py<PyAny> {
        self.events.get(py)
    }

    #[getter(hooks)]
    fn get_hooks(&self, py: Python<'_>) -> Py<PyAny> {
        self.hooks.get(py)
    }

    #[getter(todos)]
    fn get_todos(&self, py: Python<'_>) -> Py<PyAny> {
        self.todos.get(py)
    }

    #[getter(tools)]
    fn get_tools(&self, py: Python<'_>) -> Py<PyAny> {
        self.tools.get(py)
    }

    #[setter(rc)]
    fn put_rc(&self, value: Py<PyAny>) {
        self.rc.set(value);
    }
    #[setter(rc_provider)]
    fn put_rc_provider(&self, value: Py<PyAny>) {
        self.rc_provider.set(value);
    }
    #[setter(event_bus)]
    fn put_event_bus(&self, value: Py<PyAny>) {
        self.event_bus.set(value);
    }
    #[setter(llm)]
    fn put_llm(&self, value: Py<PyAny>) {
        self.llm.set(value);
    }
    #[setter(blob)]
    fn put_blob(&self, value: Py<PyAny>) {
        self.blob.set(value);
    }
    #[setter(search)]
    fn put_search(&self, value: Py<PyAny>) {
        self.search.set(value);
    }
    #[setter(skills)]
    fn put_skills(&self, value: Py<PyAny>) {
        self.skills.set(value);
    }
    #[setter(agents)]
    fn put_agents(&self, value: Py<PyAny>) {
        self.agents.set(value);
    }
    #[setter(sessions)]
    fn put_sessions(&self, value: Py<PyAny>) {
        self.sessions.set(value);
    }
    #[setter(runs)]
    fn put_runs(&self, value: Py<PyAny>) {
        self.runs.set(value);
    }
    #[setter(events)]
    fn put_events(&self, value: Py<PyAny>) {
        self.events.set(value);
    }
    #[setter(hooks)]
    fn put_hooks(&self, value: Py<PyAny>) {
        self.hooks.set(value);
    }
    #[setter(todos)]
    fn put_todos(&self, value: Py<PyAny>) {
        self.todos.set(value);
    }
    #[setter(tools)]
    fn put_tools(&self, value: Py<PyAny>) {
        self.tools.set(value);
    }

    fn __repr__(&self) -> String {
        format!("InMemoryRuntime(tenant_id={:?})", self.get_tenant_id())
    }
}

/// Wire up the full in-memory runtime.
#[pyfunction]
#[pyo3(name = "build_in_memory_runtime", signature = (*, tenant_id="test-tenant".to_string(), rc_overrides=None))]
fn build_in_memory_runtime_py(
    py: Python<'_>,
    tenant_id: String,
    rc_overrides: Option<Bound<'_, PyDict>>,
) -> PyResult<Py<PyInMemoryRuntime>> {
    let constants = py.import("protocore.runtime.runtime_constants")?;
    let rc = constants
        .getattr("default_runtime_constants")?
        .call((), rc_overrides.as_ref())?
        .unbind();
    let rc_provider = constants
        .getattr("StaticRuntimeConstantsProvider")?
        .call1((rc.clone_ref(py),))?
        .unbind();
    let event_bus = py
        .import("protocore.events")?
        .getattr("EventBus")?
        .call0()?
        .unbind();
    let adapters = py.import("protocore.tests_support.adapters")?;
    let make = |name: &str| -> PyResult<Py<PyAny>> { Ok(adapters.getattr(name)?.call0()?.unbind()) };
    Py::new(
        py,
        PyInMemoryRuntime::new(
            tenant_id,
            rc,
            rc_provider,
            event_bus,
            make("InMemoryLLMProvider")?,
            make("InMemoryBlobStore")?,
            make("InMemorySearchIndex")?,
            make("InMemorySkillStore")?,
            make("InMemoryAgentDispatch")?,
            make("InMemorySessionStore")?,
            make("InMemoryRunStore")?,
            make("InMemoryEventStream")?,
            make("InMemoryHookManager")?,
            make("InMemoryTodoStorage")?,
            make("InMemoryToolRegistry")?,
        ),
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "runtime",
        "protocore._native.tests_support.runtime",
    )?;
    m.add_class::<PyInMemoryRuntime>()?;
    m.add_function(wrap_pyfunction!(build_in_memory_runtime_py, &m)?)?;
    Ok(())
}
