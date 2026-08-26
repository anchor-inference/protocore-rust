// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::contracts::attempt_ledger::{
    AttemptLedger, AttemptRecord, DeliverableDeclaration, LedgerOutcome, VerificationRecord,
};

use crate::compat::{
    dump_json, dump_value, json_from_py, json_to_py, load_json, load_value,
    pydantic_validation_error,
};

#[pyclass(name = "DeliverableDeclaration", module = "protocore.contracts.attempt_ledger")]
#[derive(Clone)]
struct PyDeliverableDeclaration {
    inner: DeliverableDeclaration,
}

#[pymethods]
impl PyDeliverableDeclaration {
    #[new]
    #[pyo3(signature = (path, kind=None, required=true, **kwargs))]
    fn new(
        py: Python<'_>,
        path: String,
        kind: Option<String>,
        required: bool,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut inner = DeliverableDeclaration {
            path,
            kind: kind.unwrap_or_else(|| "file".into()),
            required,
            min_size_bytes: None,
            sha256_expected: None,
            declared_by_agent: String::new(),
            declared_at: chrono::Utc::now(),
            summary: None,
        };
        if let Some(kw) = kwargs {
            if let Ok(Some(v)) = kw.get_item("declared_by_agent") {
                inner.declared_by_agent = v.extract()?;
            }
            if let Ok(Some(v)) = kw.get_item("min_size_bytes") {
                inner.min_size_bytes = Some(v.extract()?);
            }
            if let Ok(Some(v)) = kw.get_item("summary") {
                inner.summary = v.extract()?;
            }
        }
        if inner.path.is_empty() {
            return Err(pydantic_validation_error(
                py,
                "DeliverableDeclaration",
                "path min_length 1",
            ));
        }
        Ok(Self { inner })
    }
    #[getter]
    fn path(&self) -> String {
        self.inner.path.clone()
    }
    #[getter]
    fn required(&self) -> bool {
        self.inner.required
    }
    #[getter]
    fn declared_by_agent(&self) -> String {
        self.inner.declared_by_agent.clone()
    }
    #[getter]
    fn kind(&self) -> String {
        self.inner.kind.clone()
    }
    #[getter]
    fn summary(&self) -> Option<String> {
        self.inner.summary.clone()
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
}

#[pyclass(name = "VerificationRecord", module = "protocore.contracts.attempt_ledger")]
#[derive(Clone)]
struct PyVerificationRecord {
    inner: VerificationRecord,
}

#[pymethods]
impl PyVerificationRecord {
    #[new]
    #[pyo3(signature = (deliverable_path, exists, valid_by_schema=None, **kwargs))]
    fn new(
        deliverable_path: String,
        exists: bool,
        valid_by_schema: Option<bool>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let _ = kwargs;
        Ok(Self {
            inner: VerificationRecord {
                when: chrono::Utc::now(),
                deliverable_path,
                exists,
                size_bytes: None,
                content_hash: None,
                valid_by_schema,
                schema_kind: None,
                verifier_id: "workspace_stat".into(),
                error: None,
            },
        })
    }
}

#[pyclass(name = "AttemptRecord", module = "protocore.contracts.attempt_ledger")]
#[derive(Clone)]
struct PyAttemptRecord {
    inner: AttemptRecord,
}

#[pymethods]
impl PyAttemptRecord {
    #[new]
    #[pyo3(signature = (agent_id, self_reported_status=None, **kwargs))]
    fn new(
        agent_id: String,
        self_reported_status: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let _ = kwargs;
        Ok(Self {
            inner: AttemptRecord {
                agent_id,
                parent_call_id: None,
                started_at: chrono::Utc::now(),
                ended_at: None,
                iteration_count: 0,
                self_reported_status: self_reported_status.unwrap_or_else(|| "unknown".into()),
                runtime_status: None,
                deliverables_touched: vec![],
                failure_class: None,
            },
        })
    }
}

#[pyclass(name = "AttemptLedger", module = "protocore.contracts.attempt_ledger")]
#[derive(Clone)]
struct PyAttemptLedger {
    inner: AttemptLedger,
}

#[pymethods]
impl PyAttemptLedger {
    #[new]
    #[pyo3(signature = (run_id, declared_deliverables=None, **kwargs))]
    fn new(
        py: Python<'_>,
        run_id: String,
        declared_deliverables: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let _ = kwargs;
        let mut inner = AttemptLedger::new(run_id);
        if let Some(decls) = declared_deliverables {
            if decls.cast::<pyo3::types::PyList>().is_ok() {
                for item in decls.try_iter()? {
                    let item = item?;
                    if let Ok(d) = item.cast::<PyDeliverableDeclaration>() {
                        inner.declare(d.borrow().inner.clone(), None, None);
                    } else {
                        let v = json_from_py(&item)?;
                        if let Ok(d) = load_value::<DeliverableDeclaration>(v) {
                            inner.declare(d, None, None);
                        }
                    }
                }
            } else if let Ok(dict) = decls.cast::<PyDict>() {
                for (_k, v) in dict.iter() {
                    if let Ok(d) = v.cast::<PyDeliverableDeclaration>() {
                        inner.declare(d.borrow().inner.clone(), None, None);
                    }
                }
            }
        }
        let _ = py;
        Ok(Self { inner })
    }

    #[pyo3(signature = (declaration, *, order=None, group=None))]
    fn declare(
        &mut self,
        declaration: Bound<'_, PyDeliverableDeclaration>,
        order: Option<i64>,
        group: Option<&str>,
    ) {
        self.inner
            .declare(declaration.borrow().inner.clone(), order, group);
    }

    fn record_attempt(&mut self, record: Bound<'_, PyAttemptRecord>) {
        self.inner.record_attempt(record.borrow().inner.clone());
    }

    fn record_verification(&mut self, record: Bound<'_, PyVerificationRecord>) {
        self.inner
            .record_verification(record.borrow().inner.clone());
    }

    fn compute_outcome(&self) -> String {
        match self.inner.compute_outcome() {
            LedgerOutcome::Completed => "completed".into(),
            LedgerOutcome::Partial => "partial".into(),
            LedgerOutcome::Failed => "failed".into(),
            LedgerOutcome::Unknown => "unknown".into(),
        }
    }

    fn required_verified_exists(&self) -> bool {
        self.inner.required_verified_exists()
    }
    fn required_verified_valid(&self) -> bool {
        self.inner.required_verified_valid()
    }
    fn unresolved_required_count(&self) -> usize {
        self.inner.unresolved_required_count()
    }
    fn declarations_by_agent(&self, py: Python<'_>, agent_id: &str) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyDeliverableDeclaration>> = self
            .inner
            .declarations_by_agent(agent_id)
            .into_iter()
            .map(|d| {
                Py::new(
                    py,
                    PyDeliverableDeclaration {
                        inner: d.clone(),
                    },
                )
            })
            .collect::<PyResult<_>>()?;
        Ok(pyo3::types::PyList::new(py, items)?.unbind().into_any())
    }

    #[getter]
    fn declared_deliverables(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let dict = PyDict::new(py);
        for (path, decl) in &self.inner.declared_deliverables {
            let obj = Py::new(
                py,
                PyDeliverableDeclaration {
                    inner: decl.clone(),
                },
            )?;
            dict.set_item(path, obj)?;
        }
        Ok(dict.unbind().into_any())
    }

    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }

    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }

    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: AttemptLedger =
            load_value(json_from_py(&obj)?).map_err(|e| {
                pydantic_validation_error(cls.py(), "AttemptLedger", &e)
            })?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "attempt_ledger",
        "protocore._native.contracts.attempt_ledger",
    )?;
    m.add_class::<PyDeliverableDeclaration>()?;
    m.add_class::<PyVerificationRecord>()?;
    m.add_class::<PyAttemptRecord>()?;
    m.add_class::<PyAttemptLedger>()?;
    Ok(())
}
