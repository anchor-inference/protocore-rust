// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyModule};

use protocore::runtime::candidate_delivery::{
    CandidateDeliveryGate, HELD_CANDIDATE_EVENT_TYPES,
};

use crate::compat::register_submodule;
use crate::contracts::verification::{
    delivery_from_py, lifecycle_from_py, wrap_candidate_released_projection, wrap_delivery,
};
use crate::runtime::events::envelope::{intern_event_type, turn_event_from_py};

/// Decide whether an internal turn event may reach a reader-facing stream.
#[pyclass(
    frozen,
    subclass,
    name = "CandidateDeliveryGate",
    module = "protocore.runtime.candidate_delivery"
)]
pub(crate) struct PyCandidateDeliveryGate {
    inner: CandidateDeliveryGate,
}

impl PyCandidateDeliveryGate {
    pub(crate) fn wrap(py: Python<'_>, inner: CandidateDeliveryGate) -> PyResult<Py<Self>> {
        Py::new(py, Self { inner })
    }
}

#[pymethods]
impl PyCandidateDeliveryGate {
    #[new]
    #[pyo3(signature = (delivery=None, expected_run_id=None, expected_root_run_id=None))]
    fn new(
        delivery: Option<Bound<'_, PyAny>>,
        expected_run_id: Option<String>,
        expected_root_run_id: Option<String>,
    ) -> PyResult<Self> {
        let delivery = delivery_from_py(delivery.as_ref())?;
        let inner =
            CandidateDeliveryGate::new(delivery, expected_run_id, expected_root_run_id)
                .map_err(PyValueError::new_err)?;
        Ok(Self { inner })
    }

    #[getter]
    fn delivery(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        wrap_delivery(py, self.inner.delivery)
    }

    #[getter]
    fn expected_run_id(&self) -> Option<String> {
        self.inner.expected_run_id.clone()
    }

    #[getter]
    fn expected_root_run_id(&self) -> Option<String> {
        self.inner.expected_root_run_id.clone()
    }

    /// Return whether reader-facing content must be held.
    #[getter]
    fn is_gated(&self) -> bool {
        self.inner.is_gated()
    }

    /// Return whether an ordinary event may reach the public stream.
    fn permits(&self, event: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(self.inner.permits(&turn_event_from_py(&event)?))
    }

    /// Validate a terminal lifecycle and return its typed projection.
    fn release(&self, py: Python<'_>, lifecycle: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let lifecycle = lifecycle_from_py(&lifecycle)?;
        let projection = self
            .inner
            .release(&lifecycle)
            .map_err(PyValueError::new_err)?;
        wrap_candidate_released_projection(py, projection)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        format!(
            "CandidateDeliveryGate(delivery={:?}, expected_run_id={:?}, expected_root_run_id={:?})",
            self.inner.delivery.map(|d| d.as_str()),
            self.inner.expected_run_id,
            self.inner.expected_root_run_id,
        )
    }
}

/// The frames a gated stream holds until its candidate is released.
///
/// Resolved on call rather than at registration: the members are the facade's
/// interned event types, and the facade is what imports this module.
#[pyfunction]
fn held_candidate_event_types(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let members: Vec<Py<PyAny>> = HELD_CANDIDATE_EVENT_TYPES
        .iter()
        .map(|kind| intern_event_type(py, *kind))
        .collect::<PyResult<_>>()?;
    Ok(PyFrozenSet::new(py, members)?.into_any().unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "candidate_delivery",
        "protocore._native.runtime.candidate_delivery",
    )?;
    m.add_class::<PyCandidateDeliveryGate>()?;
    m.add_function(wrap_pyfunction!(held_candidate_event_types, &m)?)?;
    Ok(())
}
