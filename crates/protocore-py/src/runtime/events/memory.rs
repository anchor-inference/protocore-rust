// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PyTuple};

use crate::compat::register_submodule;
use crate::runtime::events::envelope::turn_event_from_py;

/// Capture every yielded turn event for later assertions.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryTurnEventBuffer",
    module = "protocore.runtime.events.memory"
)]
pub(crate) struct PyInMemoryTurnEventBuffer {
    /// What has been captured, as the list the reference captures into.
    ///
    /// A test reads it, and seeds it to stand a run part-way through, so this
    /// is that list rather than a reading of it. Each entry is the very event
    /// that was appended, so an assertion about identity holds.
    events: Py<PyList>,
}

#[pymethods]
impl PyInMemoryTurnEventBuffer {
    #[new]
    fn new(py: Python<'_>) -> Self {
        Self {
            events: PyList::empty(py).unbind(),
        }
    }

    /// The captured events themselves.
    #[getter]
    #[pyo3(name = "_events")]
    fn captured(&self, py: Python<'_>) -> Py<PyList> {
        self.events.clone_ref(py)
    }

    /// Capture one event.
    ///
    /// It is read as a turn event before it is kept, so something that is not
    /// one is refused here rather than at the assertion that later walks the
    /// buffer; what is kept is the object that was handed over.
    fn append(&self, py: Python<'_>, event: Bound<'_, PyAny>) -> PyResult<()> {
        turn_event_from_py(&event)?;
        self.events.bind(py).append(event)
    }

    #[getter]
    fn events(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, self.events.bind(py).iter())?
            .into_any()
            .unbind())
    }

    /// The ordered event values, for an ergonomic assertion.
    fn types(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        let mut out = Vec::new();
        for event in self.events.bind(py).iter() {
            out.push(event.getattr("type")?.getattr("value")?.extract()?);
        }
        Ok(out)
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        self.events.bind(py).call_method0("clear")?;
        Ok(())
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "memory", "protocore._native.runtime.events.memory")?;
    m.add_class::<PyInMemoryTurnEventBuffer>()?;
    Ok(())
}
