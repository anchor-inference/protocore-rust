// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyAttributeError, PyFileNotFoundError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};

use protocore::contracts::attempt_ledger::DeliverableDeclaration;
use protocore::runtime::finalization_gate::{
    self as gate, DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES, DeclarationVerdict,
    FinalizationDecision, VerifyStep, WorkspaceStatResult,
};

use crate::compat::register_submodule;
use crate::contracts::attempt_ledger::{read_declaration, wrap_verification};
use crate::coroutine::{NativeCoroutine, Shared, await_py, shared};

fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

/// The stat shape the gate needs, and no more.
#[pyclass(
    frozen,
    subclass,
    name = "WorkspaceStatResult",
    module = "protocore.runtime.finalization_gate"
)]
#[derive(Clone)]
pub(crate) struct PyWorkspaceStatResult {
    inner: WorkspaceStatResult,
}

#[pymethods]
impl PyWorkspaceStatResult {
    #[new]
    #[pyo3(signature = (exists, size_bytes = None, is_file = false, is_directory = false))]
    fn new(exists: bool, size_bytes: Option<i64>, is_file: bool, is_directory: bool) -> Self {
        Self {
            inner: WorkspaceStatResult {
                exists,
                size_bytes,
                is_file,
                is_directory,
            },
        }
    }

    #[getter]
    fn exists(&self) -> bool {
        self.inner.exists
    }

    #[getter]
    fn size_bytes(&self) -> Option<i64> {
        self.inner.size_bytes
    }

    #[getter]
    fn is_file(&self) -> bool {
        self.inner.is_file
    }

    #[getter]
    fn is_directory(&self) -> bool {
        self.inner.is_directory
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.exists.hash(&mut hasher);
        self.inner.size_bytes.hash(&mut hasher);
        self.inner.is_file.hash(&mut hasher);
        self.inner.is_directory.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "WorkspaceStatResult(exists={}, size_bytes={:?}, is_file={}, is_directory={})",
            if self.inner.exists { "True" } else { "False" },
            self.inner.size_bytes,
            if self.inner.is_file { "True" } else { "False" },
            if self.inner.is_directory {
                "True"
            } else {
                "False"
            },
        )
    }
}

/// How the leader's final turn should frame its answer.
#[pyclass(
    frozen,
    subclass,
    name = "FinalizationDecision",
    module = "protocore.runtime.finalization_gate"
)]
#[derive(Clone)]
pub(crate) struct PyFinalizationDecision {
    inner: FinalizationDecision,
}

#[pymethods]
impl PyFinalizationDecision {
    #[new]
    #[pyo3(signature = (outcome, artifacts_present, artifacts_missing, prompt_injection))]
    fn new(
        outcome: String,
        artifacts_present: Vec<String>,
        artifacts_missing: Vec<String>,
        prompt_injection: String,
    ) -> Self {
        Self {
            inner: FinalizationDecision {
                outcome,
                artifacts_present,
                artifacts_missing,
                prompt_injection,
            },
        }
    }

    #[getter]
    fn outcome(&self) -> String {
        self.inner.outcome.clone()
    }

    #[getter]
    fn artifacts_present(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, &self.inner.artifacts_present)?.unbind())
    }

    #[getter]
    fn artifacts_missing(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, &self.inner.artifacts_missing)?.unbind())
    }

    #[getter]
    fn prompt_injection(&self) -> String {
        self.inner.prompt_injection.clone()
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.outcome.hash(&mut hasher);
        self.inner.artifacts_present.hash(&mut hasher);
        self.inner.artifacts_missing.hash(&mut hasher);
        self.inner.prompt_injection.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "FinalizationDecision(outcome={:?}, artifacts_present={:?}, artifacts_missing={:?}, prompt_injection={:?})",
            self.inner.outcome,
            self.inner.artifacts_present,
            self.inner.artifacts_missing,
            self.inner.prompt_injection
        )
    }
}

/// Read the four things the gate needs off whatever the workspace answered.
fn stat_from_py(value: &Bound<'_, PyAny>) -> PyResult<WorkspaceStatResult> {
    Ok(WorkspaceStatResult {
        exists: value.getattr("exists")?.is_truthy()?,
        size_bytes: value.getattr("size_bytes")?.extract().unwrap_or(None),
        is_file: value
            .getattr("is_file")
            .map(|v| v.is_truthy().unwrap_or(false))
            .unwrap_or(false),
        is_directory: value
            .getattr("is_directory")
            .map(|v| v.is_truthy().unwrap_or(false))
            .unwrap_or(false),
    })
}

/// Say that a path could not be read, on the logger the reference writes to.
fn warn(py: Python<'_>, event: &str, path: &str, error: &str) {
    let logged = || -> PyResult<()> {
        let logger = py
            .import("logging")?
            .getattr("getLogger")?
            .call1(("protocore.runtime.finalization_gate",))?;
        let extra = PyDict::new(py);
        extra.set_item("path", path)?;
        extra.set_item("error", error)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("extra", extra)?;
        logger.call_method("warning", (event,), Some(&kwargs))?;
        Ok(())
    };
    let _ = logged();
}

/// Await one call on the workspace, handing back whatever it raised.
async fn call_workspace(
    shared: &Shared,
    workspace: &Py<PyAny>,
    method: &str,
    build: impl FnOnce(Python<'_>, &Bound<'_, PyDict>) -> PyResult<()>,
    path: String,
) -> Result<Py<PyAny>, PyErr> {
    let awaitable = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        build(py, &kwargs)?;
        Ok(workspace
            .bind(py)
            .call_method(method, (path.as_str(),), Some(&kwargs))?
            .unbind())
    })?;
    await_py(shared, awaitable).await
}

/// Verify one declaration: stat it, read it when that is called for, and say
/// what was found.
///
/// Factored out because the reference publishes this step, and a host that
/// verifies a single path should not have to build a ledger to do it.
async fn verify_one(
    shared: &Shared,
    workspace: &Py<PyAny>,
    declaration: &DeliverableDeclaration,
    verifier_id: &str,
    content_verify_max_bytes: i64,
) -> Result<protocore::contracts::attempt_ledger::VerificationRecord, PyErr> {
    let path = declaration.path.clone();
    let stat = call_workspace(
        shared,
        workspace,
        "stat",
        |_py, _kwargs| Ok(()),
        path.clone(),
    )
    .await;
    let Ok(value) = stat else {
        let err = stat.expect_err("checked");
        // A workspace that says "not there" and one that could not answer are
        // both "not verified"; only the second keeps an error, and only the
        // second is worth a log line.
        let (message, note) = Python::attach(|py| {
            if err.is_instance_of::<PyFileNotFoundError>(py) {
                (None, None)
            } else {
                let text = err
                    .value(py)
                    .str()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                (Some(text.clone()), Some(text))
            }
        });
        if let Some(text) = note {
            Python::attach(|py| warn(py, "finalization_gate.stat_failed", &path, &text));
        }
        return Ok(gate::verify_stat_failed(
            declaration,
            verifier_id,
            message.as_deref(),
        ));
    };
    let stat = Python::attach(|py| stat_from_py(value.bind(py)))?;
    match gate::verify_from_stat(declaration, &stat, verifier_id, content_verify_max_bytes) {
        VerifyStep::Done(record) => Ok(*record),
        VerifyStep::ReadContent { size_bytes } => {
            let read = call_workspace(
                shared,
                workspace,
                "read_bytes",
                |_py, kwargs| kwargs.set_item("max_bytes", content_verify_max_bytes),
                path.clone(),
            )
            .await;
            let payload: Option<Vec<u8>> = match read {
                Err(err) => {
                    let text = Python::attach(|py| {
                        err.value(py)
                            .str()
                            .map(|s| s.to_string())
                            .unwrap_or_default()
                    });
                    Python::attach(|py| warn(py, "finalization_gate.read_failed", &path, &text));
                    None
                }
                Ok(value) => Python::attach(|py| {
                    let bound = value.bind(py);
                    if bound.is_none() {
                        None
                    } else {
                        bound.extract::<Vec<u8>>().ok()
                    }
                }),
            };
            Ok(gate::verify_with_payload(
                declaration,
                payload.as_deref(),
                size_bytes,
                verifier_id,
            ))
        }
    }
}

/// Verify one declaration against the workspace, without a ledger.
#[pyfunction]
#[pyo3(
    name = "_verify_one",
    signature = (
        declaration,
        *,
        workspace,
        verifier_id,
        content_verify_max_bytes,
    )
)]
fn verify_one_py(
    py: Python<'_>,
    declaration: Bound<'_, PyAny>,
    workspace: Py<PyAny>,
    verifier_id: String,
    content_verify_max_bytes: i64,
) -> PyResult<Py<PyAny>> {
    let declaration = read_declaration(py, &declaration)?;
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let record = verify_one(
            &driven_shared,
            &workspace,
            &declaration,
            &verifier_id,
            content_verify_max_bytes,
        )
        .await?;
        Python::attach(|py| wrap_verification(py, record))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Only formats where a parse failure is unambiguous get a schema check.
#[pyfunction]
#[pyo3(name = "_supports_schema_check")]
fn supports_schema_check_py(path: &str) -> bool {
    gate::supports_schema_check(path)
}

/// Best-effort content-shape validation: the kind checked, and whether it held.
#[pyfunction]
#[pyo3(name = "_schema_check_payload")]
fn schema_check_payload_py(py: Python<'_>, path: &str, payload: &[u8]) -> PyResult<Py<PyTuple>> {
    let (kind, ok) = gate::schema_check_payload(path, payload);
    Ok(PyTuple::new(py, [kind.into_pyobject(py)?, ok.into_pyobject(py)?])?.unbind())
}

/// The paths as the prompt lists them, or a stated absence.
#[pyfunction]
#[pyo3(name = "_format_paths_for_prompt")]
fn format_paths_for_prompt_py(paths: Vec<String>) -> String {
    gate::format_paths_for_prompt(&paths)
}

/// Verify each declared deliverable in the ledger.
///
/// One record per declaration is appended to the ledger — an older
/// verification is deliberately NOT replaced, because the ledger keeps the
/// history and the readers ask for the most recent one.
#[pyfunction]
#[pyo3(
    name = "verify_declared_deliverables",
    signature = (
        ledger,
        *,
        workspace,
        verifier_id = "finalization_gate".to_string(),
        content_verify_max_bytes = DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES,
    )
)]
fn verify_declared_deliverables_py(
    py: Python<'_>,
    ledger: Py<PyAny>,
    workspace: Py<PyAny>,
    verifier_id: String,
    content_verify_max_bytes: i64,
) -> PyResult<Py<PyAny>> {
    let declarations: Vec<DeliverableDeclaration> = {
        let values = ledger
            .bind(py)
            .getattr("declared_deliverables")?
            .call_method0("values")?;
        let mut read = Vec::new();
        for item in values.try_iter()? {
            read.push(read_declaration(py, &item?)?);
        }
        read
    };

    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let out: Py<PyList> = Python::attach(|py| PyList::empty(py).unbind());
        for declaration in declarations {
            let record = verify_one(
                &driven_shared,
                &workspace,
                &declaration,
                &verifier_id,
                content_verify_max_bytes,
            )
            .await?;
            Python::attach(|py| -> PyResult<()> {
                let wrapped = wrap_verification(py, record)?;
                ledger
                    .bind(py)
                    .call_method1("record_verification", (wrapped.clone_ref(py),))?;
                out.bind(py).append(wrapped)?;
                Ok(())
            })?;
        }
        Ok(out.into_any())
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// Compute the framing the leader uses for its final turn.
///
/// The concrete paths go INTO the instruction. A leader told only to "list the
/// artifacts", with no list, invents names or falls back on apologising and
/// pasting the file into the reply.
#[pyfunction]
#[pyo3(name = "decide_finalization")]
fn decide_finalization_py(
    py: Python<'_>,
    ledger: Bound<'_, PyAny>,
) -> PyResult<Py<PyFinalizationDecision>> {
    let outcome: String = ledger.call_method0("compute_outcome")?.extract()?;
    let values = ledger
        .getattr("declared_deliverables")?
        .call_method0("values")?;
    let mut verdicts: Vec<DeclarationVerdict> = Vec::new();
    for item in values.try_iter()? {
        let declaration = read_declaration(py, &item?)?;
        let latest =
            ledger.call_method1("latest_verification_for", (declaration.path.as_str(),))?;
        let latest = if latest.is_none() {
            None
        } else {
            let exists = latest.getattr("exists")?.is_truthy()?;
            let valid = latest.getattr("valid_by_schema")?;
            let valid = if valid.is_none() {
                None
            } else {
                Some(valid.is_truthy()?)
            };
            Some((exists, valid))
        };
        verdicts.push(DeclarationVerdict {
            path: declaration.path,
            required: declaration.required,
            latest,
        });
    }
    Py::new(
        py,
        PyFinalizationDecision {
            inner: gate::decide_finalization(&outcome, &verdicts),
        },
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "finalization_gate",
        "protocore._native.runtime.finalization_gate",
    )?;
    m.add(
        "DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES",
        DEFAULT_FINALIZATION_CONTENT_VERIFY_MAX_BYTES,
    )?;
    m.add_class::<PyWorkspaceStatResult>()?;
    m.add_class::<PyFinalizationDecision>()?;
    m.add_function(wrap_pyfunction!(verify_declared_deliverables_py, &m)?)?;
    m.add_function(wrap_pyfunction!(verify_one_py, &m)?)?;
    m.add_function(wrap_pyfunction!(supports_schema_check_py, &m)?)?;
    m.add_function(wrap_pyfunction!(schema_check_payload_py, &m)?)?;
    m.add_function(wrap_pyfunction!(format_paths_for_prompt_py, &m)?)?;
    m.add_function(wrap_pyfunction!(decide_finalization_py, &m)?)?;
    use protocore::runtime::finalization_gate as gate;
    m.add(
        "_FINALIZATION_PROMPT_SUCCESS_HEADER",
        gate::FINALIZATION_PROMPT_SUCCESS_HEADER,
    )?;
    m.add(
        "_FINALIZATION_PROMPT_PARTIAL_HEADER",
        gate::FINALIZATION_PROMPT_PARTIAL_HEADER,
    )?;
    m.add(
        "_FINALIZATION_PROMPT_FAILED_HEADER",
        gate::FINALIZATION_PROMPT_FAILED_HEADER,
    )?;
    m.add(
        "_FINALIZATION_PROMPT_UNKNOWN",
        gate::FINALIZATION_PROMPT_UNKNOWN,
    )?;
    Ok(())
}
