// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};

use protocore::runtime::events::memory::InMemoryTurnEventBuffer;

use crate::compat::register_submodule;
use crate::runtime::events::envelope::{turn_event_from_py, turn_event_to_py};

/// Capture every yielded turn event for later assertions.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryTurnEventBuffer",
    module = "protocore.runtime.events.memory"
)]
pub(crate) struct PyInMemoryTurnEventBuffer {
    inner: Mutex<InMemoryTurnEventBuffer>,
}

#[pymethods]
impl PyInMemoryTurnEventBuffer {
    #[new]
    fn new() -> Self {
        Self {
            inner: Mutex::new(InMemoryTurnEventBuffer::new()),
        }
    }

    fn append(&self, event: Bound<'_, PyAny>) -> PyResult<()> {
        let event = turn_event_from_py(&event)?;
        self.inner.lock().expect("event buffer").append(event);
        Ok(())
    }

    #[getter]
    fn events(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let captured: Vec<Py<PyAny>> = self
            .inner
            .lock()
            .expect("event buffer")
            .events()
            .iter()
            .map(|e| turn_event_to_py(py, e.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, captured)?.into_any().unbind())
    }

    /// The ordered event values, for an ergonomic assertion.
    fn types(&self) -> Vec<String> {
        self.inner.lock().expect("event buffer").types()
    }

    fn clear(&self) {
        self.inner.lock().expect("event buffer").clear();
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "memory", "protocore._native.runtime.events.memory")?;
    m.add_class::<PyInMemoryTurnEventBuffer>()?;
    Ok(())
}
