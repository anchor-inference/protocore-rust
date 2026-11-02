// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};

use protocore::runtime::intent::{
    IntentRecord, REPLAY_SAFE, STATUS_OPEN, commit_intent, refuse_intent_when_disabled,
    replay_policy_for, should_dispatch, should_skip_never_replay,
};

use crate::compat::{json_to_py, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// One committed intent to run a mutating tool.
#[pyclass(
    frozen,
    subclass,
    name = "IntentRecord",
    module = "protocore.runtime.intent"
)]
pub(crate) struct PyIntentRecord {
    inner: Mutex<IntentRecord>,
}

impl PyIntentRecord {
    pub(crate) fn read(&self) -> IntentRecord {
        self.inner.lock().expect("intent record").clone()
    }

    pub(crate) fn wrap(py: Python<'_>, inner: IntentRecord) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

fn record_of(obj: &Bound<'_, PyAny>) -> PyResult<IntentRecord> {
    obj.cast::<PyIntentRecord>()
        .map(|own| own.get().read())
        .map_err(|_| PyValueError::new_err("expected an IntentRecord"))
}

#[pymethods]
impl PyIntentRecord {
    #[new]
    #[pyo3(signature = (
        operation_id,
        tool_name,
        tool_call_id,
        reserved_result_ids,
        replay,
        status=STATUS_OPEN.to_string(),
        result=None,
    ))]
    fn new(
        operation_id: String,
        tool_name: String,
        tool_call_id: String,
        reserved_result_ids: Vec<String>,
        replay: String,
        status: String,
        result: Option<String>,
    ) -> Self {
        Self {
            inner: Mutex::new(IntentRecord {
                operation_id,
                tool_name,
                tool_call_id,
                reserved_result_ids,
                replay,
                status,
                result,
            }),
        }
    }

    #[getter]
    fn operation_id(&self) -> String {
        self.read().operation_id
    }
    #[setter]
    fn set_operation_id(&self, value: String) {
        self.inner.lock().expect("intent record").operation_id = value;
    }
    #[getter]
    fn tool_name(&self) -> String {
        self.read().tool_name
    }
    #[setter]
    fn set_tool_name(&self, value: String) {
        self.inner.lock().expect("intent record").tool_name = value;
    }
    #[getter]
    fn tool_call_id(&self) -> String {
        self.read().tool_call_id
    }
    #[setter]
    fn set_tool_call_id(&self, value: String) {
        self.inner.lock().expect("intent record").tool_call_id = value;
    }
    #[getter]
    fn reserved_result_ids(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyList::new(py, self.read().reserved_result_ids)?
            .into_any()
            .unbind())
    }
    #[setter]
    fn set_reserved_result_ids(&self, value: Vec<String>) {
        self.inner
            .lock()
            .expect("intent record")
            .reserved_result_ids = value;
    }
    #[getter]
    fn replay(&self) -> String {
        self.read().replay
    }
    #[setter]
    fn set_replay(&self, value: String) {
        self.inner.lock().expect("intent record").replay = value;
    }
    #[getter]
    fn status(&self) -> String {
        self.read().status
    }
    #[setter]
    fn set_status(&self, value: String) {
        self.inner.lock().expect("intent record").status = value;
    }
    #[getter]
    fn result(&self) -> Option<String> {
        self.read().result
    }
    #[setter]
    fn set_result(&self, value: Option<String>) {
        self.inner.lock().expect("intent record").result = value;
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (key, value) in self.read().to_map() {
            out.set_item(key, json_to_py(py, &value)?)?;
        }
        Ok(out.into_any().unbind())
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.read() == o.get().read())
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        let record = self.read();
        format!(
            "IntentRecord(operation_id={:?}, tool_name={:?}, status={:?})",
            record.operation_id, record.tool_name, record.status
        )
    }
}

/// Whether a tool may be replayed, read off the constants snapshot.
#[pyfunction]
#[pyo3(name = "replay_policy_for")]
fn replay_policy_for_py(tool_name: &str, rc: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(replay_policy_for(tool_name, &snapshot_from_py(&rc)?))
}

/// Build the record a dispatch commits before it runs the tool.
#[pyfunction]
#[pyo3(name = "commit_intent", signature = (*, tool_name, tool_call_id, rc))]
fn commit_intent_py(
    py: Python<'_>,
    tool_name: &str,
    tool_call_id: &str,
    rc: Bound<'_, PyAny>,
) -> PyResult<Option<Py<PyIntentRecord>>> {
    let snapshot = snapshot_from_py(&rc)?;
    let operation_id = format!(
        "op_{}",
        uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
    );
    let reserved = format!(
        "res_{}",
        uuid::Uuid::new_v4().simple().to_string()[..12].to_string()
    );
    match commit_intent(tool_name, tool_call_id, &operation_id, &reserved, &snapshot) {
        None => Ok(None),
        Some(record) => Ok(Some(PyIntentRecord::wrap(py, record)?)),
    }
}

/// Mark an intent settled, in place, and hand the same record back.
#[pyfunction]
#[pyo3(name = "settle_intent", signature = (intent, *, result))]
fn settle_intent_py(intent: Bound<'_, PyAny>, result: &str) -> PyResult<Py<PyAny>> {
    let own = intent
        .cast::<PyIntentRecord>()
        .map_err(|_| PyValueError::new_err("expected an IntentRecord"))?;
    own.get()
        .inner
        .lock()
        .expect("intent record")
        .settle(result);
    Ok(intent.unbind())
}

/// Mark an intent interrupted, in place, and hand the same record back.
#[pyfunction]
#[pyo3(name = "interrupt_intent")]
fn interrupt_intent_py(intent: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let own = intent
        .cast::<PyIntentRecord>()
        .map_err(|_| PyValueError::new_err("expected an IntentRecord"))?;
    own.get().inner.lock().expect("intent record").interrupt();
    Ok(intent.unbind())
}

/// A crash mid-never becomes a synthetic interruption; mid-safe stays open.
#[pyfunction]
#[pyo3(name = "resume_open_intents")]
fn resume_open_intents_py(py: Python<'_>, intents: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let out = PyList::empty(py);
    for item in intents.try_iter()? {
        let item = item?;
        let own = item
            .cast::<PyIntentRecord>()
            .map_err(|_| PyValueError::new_err("expected an IntentRecord"))?;
        {
            let mut held = own.get().inner.lock().expect("intent record");
            if held.status == STATUS_OPEN && held.replay != REPLAY_SAFE {
                held.interrupt();
            }
        }
        out.append(item)?;
    }
    Ok(out.into_any().unbind())
}

/// Whether an intent still authorises its dispatch.
#[pyfunction]
#[pyo3(name = "should_dispatch")]
fn should_dispatch_py(intent: Option<Bound<'_, PyAny>>) -> PyResult<bool> {
    match intent {
        None => Ok(true),
        Some(obj) if obj.is_none() => Ok(true),
        Some(obj) => Ok(should_dispatch(Some(&record_of(&obj)?))),
    }
}

/// Whether a crash left this call in the one state that must not be retried.
#[pyfunction]
#[pyo3(name = "should_skip_never_replay")]
fn should_skip_never_replay_py(intent: Option<Bound<'_, PyAny>>) -> PyResult<bool> {
    match intent {
        None => Ok(false),
        Some(obj) if obj.is_none() => Ok(false),
        Some(obj) => Ok(should_skip_never_replay(Some(&record_of(&obj)?))),
    }
}

/// Refuse the mechanism when the scope has it turned off.
#[pyfunction]
#[pyo3(name = "refuse_intent_when_disabled")]
fn refuse_intent_when_disabled_py(enabled: bool) -> PyResult<()> {
    refuse_intent_when_disabled(enabled).map_err(PyValueError::new_err)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "intent", "protocore._native.runtime.intent")?;
    m.add_class::<PyIntentRecord>()?;
    m.add_function(wrap_pyfunction!(replay_policy_for_py, &m)?)?;
    m.add_function(wrap_pyfunction!(commit_intent_py, &m)?)?;
    m.add_function(wrap_pyfunction!(settle_intent_py, &m)?)?;
    m.add_function(wrap_pyfunction!(interrupt_intent_py, &m)?)?;
    m.add_function(wrap_pyfunction!(resume_open_intents_py, &m)?)?;
    m.add_function(wrap_pyfunction!(should_dispatch_py, &m)?)?;
    m.add_function(wrap_pyfunction!(should_skip_never_replay_py, &m)?)?;
    m.add_function(wrap_pyfunction!(refuse_intent_when_disabled_py, &m)?)?;
    Ok(())
}
