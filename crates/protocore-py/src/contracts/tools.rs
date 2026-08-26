// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};
use serde_json::Value;

use protocore::contracts::tools::{
    ToolContext, SUBAGENT_DISPATCH_GROUP_METADATA_KEY, SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    SUBAGENT_TREE_PERMIT_METADATA_KEY,
};
use protocore::contracts::verification::{EvidenceProducerBinding, RunTreeOrigin};

use crate::compat::{
    dump_json, dump_value, frozen_error, json_from_py, json_to_py, kwargs_to_value, load_value,
    py_to_value, pydantic_validation_error, register_submodule,
};

fn ve(py: Python<'_>, msg: impl ToString) -> PyErr {
    pydantic_validation_error(py, "ToolContext", &msg.to_string())
}

fn opt_origin(py: Python<'_>, obj: Option<Bound<'_, PyAny>>) -> PyResult<Option<RunTreeOrigin>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    if obj.is_none() {
        return Ok(None);
    }
    if obj.hasattr("model_dump")? {
        if let Ok(dumped) = obj.call_method0("model_dump") {
            return Ok(Some(
                load_value(py_to_value(&dumped)?).map_err(|e| ve(py, e))?,
            ));
        }
    }
    Ok(Some(load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?))
}

fn opt_binding(
    py: Python<'_>,
    obj: Option<Bound<'_, PyAny>>,
) -> PyResult<Option<EvidenceProducerBinding>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    if obj.is_none() {
        return Ok(None);
    }
    if obj.hasattr("model_dump")? {
        if let Ok(dumped) = obj.call_method0("model_dump") {
            let inner: EvidenceProducerBinding =
                load_value(py_to_value(&dumped)?).map_err(|e| ve(py, e))?;
            inner.validate().map_err(|e| ve(py, e))?;
            return Ok(Some(inner));
        }
    }
    let inner: EvidenceProducerBinding = load_value(py_to_value(&obj)?).map_err(|e| ve(py, e))?;
    inner.validate().map_err(|e| ve(py, e))?;
    Ok(Some(inner))
}

#[pyclass(frozen, name = "ToolContext", module = "protocore.contracts.tools")]
#[derive(Clone)]
struct PyToolContext {
    inner: ToolContext,
}

#[pymethods]
impl PyToolContext {
    #[new]
    #[pyo3(signature = (tenant_id, run_id, session_id, account_id=None, workspace_id=None, evidence_origin=None, evidence_producer_binding=None, evidence_admission_deferred=false, metadata=None, **_kwargs))]
    fn new(
        py: Python<'_>,
        tenant_id: String,
        run_id: String,
        session_id: String,
        account_id: Option<String>,
        workspace_id: Option<String>,
        evidence_origin: Option<Bound<'_, PyAny>>,
        evidence_producer_binding: Option<Bound<'_, PyAny>>,
        evidence_admission_deferred: bool,
        metadata: Option<Bound<'_, PyAny>>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let metadata = match metadata {
            Some(m) => load_value(json_from_py(&m)?).map_err(|e| ve(py, e))?,
            None => Default::default(),
        };
        Ok(Self {
            inner: ToolContext {
                tenant_id,
                account_id: account_id.unwrap_or_default(),
                run_id,
                session_id,
                workspace_id,
                evidence_origin: opt_origin(py, evidence_origin)?,
                evidence_producer_binding: opt_binding(py, evidence_producer_binding)?,
                evidence_admission_deferred,
                metadata,
            },
        })
    }

    fn __setattr__(&self, py: Python<'_>, _name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "ToolContext"))
    }

    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn account_id(&self) -> String {
        self.inner.account_id.clone()
    }
    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    #[getter]
    fn session_id(&self) -> String {
        self.inner.session_id.clone()
    }
    #[getter]
    fn workspace_id(&self) -> Option<String> {
        self.inner.workspace_id.clone()
    }
    #[getter]
    fn evidence_origin(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.inner.evidence_origin {
            Some(o) => json_to_py(py, &dump_value(o)?),
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn evidence_producer_binding(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.inner.evidence_producer_binding {
            Some(b) => json_to_py(py, &dump_value(b)?),
            None => Ok(py.None()),
        }
    }
    #[getter]
    fn evidence_admission_deferred(&self) -> bool {
        self.inner.evidence_admission_deferred
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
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
        let inner: ToolContext =
            load_value(py_to_value(&obj)?).map_err(|e| ve(cls.py(), e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "tools", "protocore._native.contracts.tools")?;
    m.add(
        "SUBAGENT_DISPATCH_ORDER_METADATA_KEY",
        SUBAGENT_DISPATCH_ORDER_METADATA_KEY,
    )?;
    m.add(
        "SUBAGENT_DISPATCH_GROUP_METADATA_KEY",
        SUBAGENT_DISPATCH_GROUP_METADATA_KEY,
    )?;
    m.add(
        "SUBAGENT_TREE_PERMIT_METADATA_KEY",
        SUBAGENT_TREE_PERMIT_METADATA_KEY,
    )?;
    m.add_class::<PyToolContext>()?;
    Ok(())
}
