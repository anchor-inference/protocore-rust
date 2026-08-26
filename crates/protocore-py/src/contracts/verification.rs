// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyModule, PyType};

use protocore::contracts::verification::{
    assert_verification_transition, is_terminal_verification_state, terminal_verification_states,
    ArtifactDeclaration, CandidateBundle, CandidateReleasedProjection, CitationSpan, DeliveryMode,
    EvidenceLedger, EvidenceLedgerReference, EvidenceProducerBinding, EvidenceRecord,
    InheritedEvidencePrefix, ReleaseDecision, RequirementsManifest, ResolvedVerificationBinding,
    ResolvedVerificationCheck, RunTreeOrigin, VerificationBudget, VerificationCheckResult,
    VerificationCheckSelector, VerificationCheckStatus, VerificationDelivery,
    VerificationExecutionBindingReference, VerificationExecutionPlan, VerificationFinding,
    VerificationLifecycle, VerificationMode, VerificationProfile, VerificationReport,
    VerificationResourceUse, VerificationSeverity, VerificationState,
};

use crate::compat::{intern_enum_iter, pydantic_validation_error, register_submodule};
use crate::frozen_py_model;

fn intern_state(py: Python<'_>, inner: VerificationState) -> PyResult<Py<PyVerificationState>> {
    let cls = py
        .import("protocore._native.contracts.verification")?
        .getattr("VerificationState")?;
    Ok(cls
        .getattr(inner.as_str())?
        .cast::<PyVerificationState>()?
        .clone()
        .unbind())
}

#[pyclass(frozen, name = "VerificationState", module = "protocore.contracts.verification")]
#[derive(Clone, Copy)]
struct PyVerificationState {
    inner: VerificationState,
}

#[pymethods]
impl PyVerificationState {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return intern_state(py, own.get().inner);
        }
        let s: String = value.extract()?;
        intern_state(py, VerificationState::parse(&s).map_err(pyo3::exceptions::PyValueError::new_err)?)
    }
    fn __str__(&self) -> &'static str {
        self.inner.as_str()
    }
    fn __hash__(&self) -> isize {
        self.inner.as_str().as_bytes().iter().fold(0isize, |h, b| h.wrapping_mul(31).wrapping_add(*b as isize))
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
    #[getter]
    fn value(&self) -> &'static str {
        self.inner.as_str()
    }
    #[classmethod]
    fn __iter__<'py>(cls: &Bound<'py, PyType>) -> PyResult<Bound<'py, PyAny>> {
        intern_enum_iter(
            cls,
            &[
                "not_requested",
                "executing",
                "candidate_ready",
                "verifying",
                "repair_requested",
                "pickup",
                "released",
                "warned",
                "blocked",
                "failed",
                "cancelled",
                "budget_exhausted",
            ],
        )
    }
}

macro_rules! wire_enum {
    ($pystruct:ident, $pyname:literal, $ty:ty, $parse:path, $as_str:ident) => {
        #[pyclass(frozen, name = $pyname, module = "protocore.contracts.verification")]
        #[derive(Clone, Copy)]
        struct $pystruct {
            inner: $ty,
        }
        #[pymethods]
        impl $pystruct {
            #[new]
            fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
                if let Ok(own) = value.cast::<Self>() {
                    return Ok(own.clone().unbind());
                }
                let s: String = value.extract()?;
                let inner = $parse(&s).map_err(pyo3::exceptions::PyValueError::new_err)?;
                let cls = py
                    .import("protocore._native.contracts.verification")?
                    .getattr($pyname)?;
                Ok(cls.getattr(inner.$as_str())?.cast::<Self>()?.clone().unbind())
            }
            fn __str__(&self) -> &'static str {
                self.inner.$as_str()
            }
            fn __hash__(&self) -> isize {
                self.inner.$as_str().as_bytes().iter().fold(0isize, |h, b| h.wrapping_mul(31).wrapping_add(*b as isize))
            }
            #[getter]
            fn value(&self) -> &'static str {
                self.inner.$as_str()
            }
            fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
                if let Ok(o) = other.cast::<Self>() {
                    return Ok(self.inner == o.get().inner);
                }
                if let Ok(s) = other.extract::<String>() {
                    return Ok(self.inner.$as_str() == s);
                }
                Ok(false)
            }
        }
    };
}

wire_enum!(PyDeliveryMode, "DeliveryMode", DeliveryMode, DeliveryMode::parse, as_str);
wire_enum!(PyVerificationMode, "VerificationMode", VerificationMode, VerificationMode::parse, as_str);
wire_enum!(PyVerificationDelivery, "VerificationDelivery", VerificationDelivery, VerificationDelivery::parse, as_str);
wire_enum!(PyVerificationCheckStatus, "VerificationCheckStatus", VerificationCheckStatus, VerificationCheckStatus::parse, as_str);
wire_enum!(PyVerificationSeverity, "VerificationSeverity", VerificationSeverity, VerificationSeverity::parse, as_str);
wire_enum!(PyReleaseDecision, "ReleaseDecision", ReleaseDecision, ReleaseDecision::parse, as_str);

frozen_py_model!(PyRequirementsManifest, "RequirementsManifest", "protocore.contracts.verification", RequirementsManifest);
frozen_py_model!(PyArtifactDeclaration, "ArtifactDeclaration", "protocore.contracts.verification", ArtifactDeclaration);
frozen_py_model!(PyCitationSpan, "CitationSpan", "protocore.contracts.verification", CitationSpan);
frozen_py_model!(PyEvidenceRecord, "EvidenceRecord", "protocore.contracts.verification", EvidenceRecord);
frozen_py_model!(PyInheritedEvidencePrefix, "InheritedEvidencePrefix", "protocore.contracts.verification", InheritedEvidencePrefix);
frozen_py_model!(PyEvidenceLedger, "EvidenceLedger", "protocore.contracts.verification", EvidenceLedger);
frozen_py_model!(PyEvidenceLedgerReference, "EvidenceLedgerReference", "protocore.contracts.verification", EvidenceLedgerReference);
frozen_py_model!(PyCandidateBundle, "CandidateBundle", "protocore.contracts.verification", CandidateBundle);
frozen_py_model!(PyVerificationCheckSelector, "VerificationCheckSelector", "protocore.contracts.verification", VerificationCheckSelector);
frozen_py_model!(PyVerificationExecutionBindingReference, "VerificationExecutionBindingReference", "protocore.contracts.verification", VerificationExecutionBindingReference);
frozen_py_model!(PyResolvedVerificationCheck, "ResolvedVerificationCheck", "protocore.contracts.verification", ResolvedVerificationCheck);
frozen_py_model!(PyVerificationExecutionPlan, "VerificationExecutionPlan", "protocore.contracts.verification", VerificationExecutionPlan);
frozen_py_model!(PyResolvedVerificationBinding, "ResolvedVerificationBinding", "protocore.contracts.verification", ResolvedVerificationBinding);
frozen_py_model!(PyVerificationBudget, "VerificationBudget", "protocore.contracts.verification", VerificationBudget);
frozen_py_model!(PyVerificationProfile, "VerificationProfile", "protocore.contracts.verification", VerificationProfile);
frozen_py_model!(PyVerificationFinding, "VerificationFinding", "protocore.contracts.verification", VerificationFinding);
frozen_py_model!(PyVerificationResourceUse, "VerificationResourceUse", "protocore.contracts.verification", VerificationResourceUse);
frozen_py_model!(PyVerificationCheckResult, "VerificationCheckResult", "protocore.contracts.verification", VerificationCheckResult);
frozen_py_model!(PyVerificationReport, "VerificationReport", "protocore.contracts.verification", VerificationReport);
frozen_py_model!(PyCandidateReleasedProjection, "CandidateReleasedProjection", "protocore.contracts.verification", CandidateReleasedProjection);
frozen_py_model!(PyVerificationLifecycle, "VerificationLifecycle", "protocore.contracts.verification", VerificationLifecycle);

#[pyclass(frozen, name = "RunTreeOrigin", module = "protocore.contracts.verification")]
#[derive(Clone)]
struct PyRunTreeOrigin {
    inner: RunTreeOrigin,
}

#[pymethods]
impl PyRunTreeOrigin {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let inner: RunTreeOrigin = crate::compat::load_value(crate::compat::kwargs_to_value(kwargs)?)
            .map_err(|e| pydantic_validation_error(py, "RunTreeOrigin", &e))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(py, "RunTreeOrigin", &e))?;
        Ok(Self { inner })
    }
    fn belongs_to_root(&self, run_id: &str) -> bool {
        self.inner.belongs_to_root(run_id)
    }
    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    #[getter]
    fn root_run_id(&self) -> String {
        self.inner.root_run_id.clone()
    }
    #[getter]
    fn depth(&self) -> i64 {
        self.inner.depth
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        crate::compat::json_to_py(py, &crate::compat::dump_value(&self.inner)?)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: RunTreeOrigin = crate::compat::load_value(crate::compat::py_to_value(&obj)?)
            .map_err(|e| pydantic_validation_error(cls.py(), "RunTreeOrigin", &e))?;
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(cls.py(), "RunTreeOrigin", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
}

#[pyclass(frozen, name = "EvidenceProducerBinding", module = "protocore.contracts.verification")]
#[derive(Clone)]
struct PyEvidenceProducerBinding {
    inner: EvidenceProducerBinding,
}

#[pymethods]
impl PyEvidenceProducerBinding {
    #[new]
    #[pyo3(signature = (producer_id, producer_revision, **kwargs))]
    fn new(
        py: Python<'_>,
        producer_id: String,
        producer_revision: String,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let _ = kwargs;
        let inner = EvidenceProducerBinding {
            producer_id,
            producer_revision,
        };
        inner
            .validate()
            .map_err(|e| pydantic_validation_error(py, "EvidenceProducerBinding", &e))?;
        Ok(Self { inner })
    }
    #[getter]
    fn producer_id(&self) -> String {
        self.inner.producer_id.clone()
    }
    #[getter]
    fn producer_revision(&self) -> String {
        self.inner.producer_revision.clone()
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        crate::compat::json_to_py(py, &crate::compat::dump_value(&self.inner)?)
    }
}

#[pyfunction]
fn py_is_terminal(state: Bound<'_, PyAny>) -> PyResult<bool> {
    let s: String = if let Ok(own) = state.cast::<PyVerificationState>() {
        own.get().inner.as_str().to_string()
    } else {
        state.extract()?
    };
    let st = VerificationState::parse(&s).map_err(pyo3::exceptions::PyValueError::new_err)?;
    Ok(is_terminal_verification_state(st))
}

#[pyfunction]
fn py_assert_transition(from: Bound<'_, PyAny>, to: Bound<'_, PyAny>) -> PyResult<()> {
    let parse = |v: Bound<'_, PyAny>| -> PyResult<VerificationState> {
        if let Ok(own) = v.cast::<PyVerificationState>() {
            return Ok(own.get().inner);
        }
        let s: String = v.extract()?;
        VerificationState::parse(&s).map_err(pyo3::exceptions::PyValueError::new_err)
    };
    assert_verification_transition(parse(from)?, parse(to)?).map_err(|e| {
        pyo3::exceptions::PyValueError::new_err(e.to_string())
    })
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = register_submodule(
        parent,
        "verification",
        "protocore._native.contracts.verification",
    )?;
    m.add_class::<PyVerificationState>()?;
    m.add_class::<PyDeliveryMode>()?;
    m.add_class::<PyVerificationMode>()?;
    m.add_class::<PyVerificationDelivery>()?;
    m.add_class::<PyVerificationCheckStatus>()?;
    m.add_class::<PyVerificationSeverity>()?;
    m.add_class::<PyReleaseDecision>()?;
    m.add_class::<PyRunTreeOrigin>()?;
    m.add_class::<PyEvidenceProducerBinding>()?;
    m.add_class::<PyRequirementsManifest>()?;
    m.add_class::<PyArtifactDeclaration>()?;
    m.add_class::<PyCitationSpan>()?;
    m.add_class::<PyEvidenceRecord>()?;
    m.add_class::<PyInheritedEvidencePrefix>()?;
    m.add_class::<PyEvidenceLedger>()?;
    m.add_class::<PyEvidenceLedgerReference>()?;
    m.add_class::<PyCandidateBundle>()?;
    m.add_class::<PyVerificationCheckSelector>()?;
    m.add_class::<PyVerificationExecutionBindingReference>()?;
    m.add_class::<PyResolvedVerificationCheck>()?;
    m.add_class::<PyVerificationExecutionPlan>()?;
    m.add_class::<PyResolvedVerificationBinding>()?;
    m.add_class::<PyVerificationBudget>()?;
    m.add_class::<PyVerificationProfile>()?;
    m.add_class::<PyVerificationFinding>()?;
    m.add_class::<PyVerificationResourceUse>()?;
    m.add_class::<PyVerificationCheckResult>()?;
    m.add_class::<PyVerificationReport>()?;
    m.add_class::<PyCandidateReleasedProjection>()?;
    m.add_class::<PyVerificationLifecycle>()?;

    {
        let cls = m.getattr("VerificationState")?;
        for s in VerificationState::ALL {
            cls.setattr(
                s.as_str(),
                Py::new(py, PyVerificationState { inner: s })?,
            )?;
        }
    }

    let set_enum = |cls_name: &str, items: Vec<(&str, Py<PyAny>)>| -> PyResult<()> {
        let cls = m.getattr(cls_name)?;
        for (name, obj) in items {
            cls.setattr(name, obj)?;
        }
        Ok(())
    };
    set_enum(
        "DeliveryMode",
        ["inline", "artifact", "both"]
            .into_iter()
            .map(|n| {
                (
                    n,
                    Py::new(
                        py,
                        PyDeliveryMode {
                            inner: DeliveryMode::parse(n).unwrap(),
                        },
                    )
                    .unwrap()
                    .into_any(),
                )
            })
            .collect(),
    )?;
    set_enum(
        "VerificationMode",
        ["shadow", "warn", "enforce"]
            .into_iter()
            .map(|n| {
                (
                    n,
                    Py::new(
                        py,
                        PyVerificationMode {
                            inner: VerificationMode::parse(n).unwrap(),
                        },
                    )
                    .unwrap()
                    .into_any(),
                )
            })
            .collect(),
    )?;
    set_enum(
        "VerificationDelivery",
        ["optimistic", "gated"]
            .into_iter()
            .map(|n| {
                (
                    n,
                    Py::new(
                        py,
                        PyVerificationDelivery {
                            inner: VerificationDelivery::parse(n).unwrap(),
                        },
                    )
                    .unwrap()
                    .into_any(),
                )
            })
            .collect(),
    )?;
    set_enum(
        "VerificationCheckStatus",
        [("pass", "passed"), ("fail", "failed"), ("error", "error"), ("skip", "skipped")]
            .into_iter()
            .map(|(wire, _)| {
                (
                    wire,
                    Py::new(
                        py,
                        PyVerificationCheckStatus {
                            inner: VerificationCheckStatus::parse(wire).unwrap(),
                        },
                    )
                    .unwrap()
                    .into_any(),
                )
            })
            .collect(),
    )?;
    // Community uses passed="pass" member name `passed`
    {
        let cls = m.getattr("VerificationCheckStatus")?;
        cls.setattr("passed", cls.getattr("pass")?)?;
        cls.setattr("failed", cls.getattr("fail")?)?;
        cls.setattr("skipped", cls.getattr("skip")?)?;
    }
    set_enum(
        "VerificationSeverity",
        ["info", "low", "medium", "high", "critical"]
            .into_iter()
            .map(|n| {
                (
                    n,
                    Py::new(
                        py,
                        PyVerificationSeverity {
                            inner: VerificationSeverity::parse(n).unwrap(),
                        },
                    )
                    .unwrap()
                    .into_any(),
                )
            })
            .collect(),
    )?;
    set_enum(
        "ReleaseDecision",
        ["release", "warn", "block"]
            .into_iter()
            .map(|n| {
                (
                    n,
                    Py::new(
                        py,
                        PyReleaseDecision {
                            inner: ReleaseDecision::parse(n).unwrap(),
                        },
                    )
                    .unwrap()
                    .into_any(),
                )
            })
            .collect(),
    )?;

    let mut terminal = Vec::new();
    for st in terminal_verification_states() {
        terminal.push(intern_state(py, st)?);
    }
    m.add("TERMINAL_VERIFICATION_STATES", PyFrozenSet::new(py, terminal)?)?;
    m.add_function(wrap_pyfunction!(py_is_terminal, &m)?)?;
    m.add_function(wrap_pyfunction!(py_assert_transition, &m)?)?;
    m.setattr("is_terminal_verification_state", m.getattr("py_is_terminal")?)?;
    m.setattr(
        "assert_verification_transition",
        m.getattr("py_assert_transition")?,
    )?;
    Ok(())
}
