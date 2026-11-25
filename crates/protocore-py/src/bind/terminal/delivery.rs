// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.candidate_delivery` over
//! `protocore::runtime::candidate_delivery`.
//!
//! `CandidateDeliveryGate` is the pin's frozen dataclass with a
//! `__post_init__`: the constructor binds the fields as the dataclass
//! `__init__` does (`types::dataclass::bind_init`) and then runs the crate's
//! check, so a gated delivery without its identities raises the pin's
//! `ValueError`. Equality, hashing, `repr`, pickling and the frozen
//! assignment are the dataclass ones; `dataclasses` reads the declarations
//! the types area adds to every native class of the catalog.

use protocore::contracts::evidence::VerificationDelivery;
use protocore::runtime::candidate_delivery::{CandidateDeliveryGate, HELD_CANDIDATE_EVENT_TYPES};
use protocore::runtime::events::EventType;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyModule, PyTuple};

use crate::bind::leaves::{facade_attr, publish_lazy};
use crate::surface::namespace;
use crate::types::dataclass::{DataclassSpec, bind_init, compared, frozen_error, repr_of, spec};

use super::common::model;

const MODULE: &str = "protocore.runtime.candidate_delivery";
const NAME: &str = "CandidateDeliveryGate";

fn gate_spec() -> &'static DataclassSpec {
    spec(MODULE, NAME).expect("the catalog declares CandidateDeliveryGate")
}

#[pyclass(
    frozen,
    module = "protocore.runtime.candidate_delivery",
    name = "CandidateDeliveryGate"
)]
pub(crate) struct PyCandidateDeliveryGate {
    /// The fields as given: `delivery`, `expected_run_id`, `expected_root_run_id`.
    values: Vec<Py<PyAny>>,
    gate: CandidateDeliveryGate,
}

crate::gc::gc_class!(PyCandidateDeliveryGate { traverse: [values] });

/// The `VerificationDelivery` member `value` is, or `None` (the pin compares
/// with `is`, so only the enum's own members count).
fn delivery_of(value: &Bound<'_, PyAny>) -> PyResult<Option<VerificationDelivery>> {
    if value.is_none() {
        return Ok(None);
    }
    let py = value.py();
    let kind = facade_attr(py, "protocore.contracts.evidence", "VerificationDelivery")?;
    for member in [
        VerificationDelivery::Gated,
        VerificationDelivery::Optimistic,
    ] {
        if kind.getattr(member.as_str())?.is(value) {
            return Ok(Some(member));
        }
    }
    // A value that is no member is neither gated nor `None`: ungated.
    Ok(Some(VerificationDelivery::Optimistic))
}

fn optional_str(value: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if value.is_none() {
        return Ok(None);
    }
    match value.extract::<String>() {
        Ok(text) => Ok(Some(text)),
        // `not value` of a non-string: falsy is missing; anything else
        // cannot be stripped, as on the pin.
        Err(_) if !value.is_truthy()? => Ok(None),
        Err(_) => Err(PyTypeError::new_err(format!(
            "'{}' object has no attribute 'strip'",
            value.get_type().name()?
        ))),
    }
}

#[pymethods]
impl PyCandidateDeliveryGate {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn __new__(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let values = bind_init(py, gate_spec(), args, kwargs)?;
        let gate = CandidateDeliveryGate {
            delivery: delivery_of(values[0].bind(py))?,
            expected_run_id: optional_str(values[1].bind(py))?,
            expected_root_run_id: optional_str(values[2].bind(py))?,
        };
        gate.check().map_err(|e| PyValueError::new_err(e.0))?;
        Ok(Self { values, gate })
    }

    #[getter]
    fn delivery(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[0].clone_ref(py)
    }

    #[getter]
    fn expected_run_id(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[1].clone_ref(py)
    }

    #[getter]
    fn expected_root_run_id(&self, py: Python<'_>) -> Py<PyAny> {
        self.values[2].clone_ref(py)
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, ["delivery", "expected_run_id", "expected_root_run_id"])?.unbind())
    }

    /// `is_gated`.
    #[getter]
    fn is_gated(&self) -> bool {
        self.gate.is_gated()
    }

    /// `permits(event)`: reads only `event.type`.
    fn permits(&self, event: &Bound<'_, PyAny>) -> PyResult<bool> {
        if !self.gate.is_gated() {
            return Ok(true);
        }
        let value: String = event.getattr("type")?.getattr("value")?.extract()?;
        let kind = EventType::parse(&value);
        Ok(match kind {
            Some(kind) => self.gate.permits_type(kind),
            None => true,
        })
    }

    /// `release(lifecycle)`.
    fn release(&self, lifecycle: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let py = lifecycle.py();
        if !self.gate.is_gated() {
            return Err(PyValueError::new_err(
                "candidate release capability requires gated delivery",
            ));
        }
        let native = model(lifecycle)?;
        let projection = self
            .gate
            .release(&native)
            .map_err(|e| PyValueError::new_err(e.0))?;
        let kind = facade_attr(
            py,
            "protocore.contracts.evidence",
            "CandidateReleasedProjection",
        )?;
        let dumped = protocore::json_utils::marker::to_string(&projection)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(kind
            .call_method1("model_validate_json", (dumped,))?
            .unbind())
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, gate_spec(), name, false))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_error(py, gate_spec(), name, true))
    }

    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyTuple>)> {
        let py = slf.py();
        let args = PyTuple::new(py, slf.get().values.iter().map(|v| v.bind(py)))?;
        Ok((slf.get_type().into_any(), args))
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::pyclass::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !matches!(
            op,
            pyo3::pyclass::CompareOp::Eq | pyo3::pyclass::CompareOp::Ne
        ) || !other.get_type().is(slf.get_type())
        {
            return Ok(py.NotImplemented());
        }
        let Ok(other) = other.cast::<Self>() else {
            return Ok(py.NotImplemented());
        };
        let mine = compared(py, gate_spec(), &slf.get().values)?;
        let theirs = compared(py, gate_spec(), &other.get().values)?;
        let equal = mine.eq(theirs)?;
        let answer = if matches!(op, pyo3::pyclass::CompareOp::Eq) {
            equal
        } else {
            !equal
        };
        Ok(pyo3::types::PyBool::new(py, answer)
            .to_owned()
            .into_any()
            .unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        compared(py, gate_spec(), &self.values)?.hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        repr_of(py, gate_spec(), &self.values)
    }
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        // Made of the leaves area's `EventType` members on first access, so
        // the extension's import does not import the facade.
        "_HELD_CANDIDATE_EVENT_TYPES" => {
            let event_type = facade_attr(py, "protocore.runtime.events", "EventType")?;
            let held: Vec<Bound<'_, PyAny>> = HELD_CANDIDATE_EVENT_TYPES
                .iter()
                .map(|kind| event_type.call1((kind.as_str(),)))
                .collect::<PyResult<_>>()?;
            Some(PyFrozenSet::new(py, &held)?.into_any().unbind())
        }
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add_class::<PyCandidateDeliveryGate>()?;
    publish_lazy(m, MODULE, lazy)
}
