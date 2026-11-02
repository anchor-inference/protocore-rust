// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};

use protocore::runtime::usage_ledger::{
    UsageRow, from_seq, next_seq, refuse_ledger_when_disabled, session_total,
};

use crate::compat::{json_to_py, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// One recorded unit of spend.
#[pyclass(
    frozen,
    subclass,
    name = "UsageRow",
    module = "protocore.runtime.usage_ledger"
)]
pub(crate) struct PyUsageRow {
    inner: Mutex<UsageRow>,
}

impl PyUsageRow {
    pub(crate) fn read(&self) -> UsageRow {
        self.inner.lock().expect("usage row").clone()
    }

    pub(crate) fn wrap(py: Python<'_>, inner: UsageRow) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

fn rows_from_py(obj: &Bound<'_, PyAny>) -> PyResult<(Vec<Py<PyUsageRow>>, Vec<UsageRow>)> {
    let mut held = Vec::new();
    let mut read = Vec::new();
    for item in obj.try_iter()? {
        let item = item?;
        let own = item
            .cast::<PyUsageRow>()
            .map_err(|_| PyValueError::new_err("expected a UsageRow"))?;
        read.push(own.get().read());
        held.push(own.clone().unbind());
    }
    Ok((held, read))
}

#[pymethods]
impl PyUsageRow {
    #[new]
    #[pyo3(signature = (seq, kind, run_id, operation_id, input_tokens, output_tokens, success))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        seq: i64,
        kind: String,
        run_id: String,
        operation_id: Option<String>,
        input_tokens: i64,
        output_tokens: i64,
        success: bool,
    ) -> Self {
        Self {
            inner: Mutex::new(UsageRow {
                seq,
                kind,
                run_id,
                operation_id,
                input_tokens,
                output_tokens,
                success,
            }),
        }
    }

    #[getter]
    fn seq(&self) -> i64 {
        self.read().seq
    }
    #[setter]
    fn set_seq(&self, value: i64) {
        self.inner.lock().expect("usage row").seq = value;
    }
    #[getter]
    fn kind(&self) -> String {
        self.read().kind
    }
    #[setter]
    fn set_kind(&self, value: String) {
        self.inner.lock().expect("usage row").kind = value;
    }
    #[getter]
    fn run_id(&self) -> String {
        self.read().run_id
    }
    #[setter]
    fn set_run_id(&self, value: String) {
        self.inner.lock().expect("usage row").run_id = value;
    }
    #[getter]
    fn operation_id(&self) -> Option<String> {
        self.read().operation_id
    }
    #[setter]
    fn set_operation_id(&self, value: Option<String>) {
        self.inner.lock().expect("usage row").operation_id = value;
    }
    #[getter]
    fn input_tokens(&self) -> i64 {
        self.read().input_tokens
    }
    #[setter]
    fn set_input_tokens(&self, value: i64) {
        self.inner.lock().expect("usage row").input_tokens = value;
    }
    #[getter]
    fn output_tokens(&self) -> i64 {
        self.read().output_tokens
    }
    #[setter]
    fn set_output_tokens(&self, value: i64) {
        self.inner.lock().expect("usage row").output_tokens = value;
    }
    #[getter]
    fn success(&self) -> bool {
        self.read().success
    }
    #[setter]
    fn set_success(&self, value: bool) {
        self.inner.lock().expect("usage row").success = value;
    }

    /// Both directions of one row, summed.
    #[getter]
    fn total_tokens(&self) -> i64 {
        self.read().total_tokens()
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
        let row = self.read();
        format!(
            "UsageRow(seq={}, kind={:?}, run_id={:?}, success={})",
            row.seq, row.kind, row.run_id, row.success
        )
    }
}

/// Append one row, or hand the ledger back untouched when it is turned off.
#[pyfunction]
#[pyo3(
    name = "append_usage",
    signature = (rows, *, kind, run_id, input_tokens, output_tokens, success, operation_id=None, rc)
)]
#[allow(clippy::too_many_arguments)]
fn append_usage_py(
    py: Python<'_>,
    rows: Bound<'_, PyAny>,
    kind: String,
    run_id: String,
    input_tokens: i64,
    output_tokens: i64,
    success: bool,
    operation_id: Option<String>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let snapshot = snapshot_from_py(&rc)?;
    let (held, read) = rows_from_py(&rows)?;
    let out = PyList::empty(py);
    for row in held {
        out.append(row)?;
    }
    if !snapshot.usage_ledger_enabled {
        return Ok(out.into_any().unbind());
    }
    out.append(PyUsageRow::wrap(
        py,
        UsageRow {
            seq: next_seq(&read),
            kind,
            run_id,
            operation_id,
            input_tokens,
            output_tokens,
            success,
        },
    )?)?;
    Ok(out.into_any().unbind())
}

/// Every token this session has spent.
#[pyfunction]
#[pyo3(name = "session_total")]
fn session_total_py(rows: Bound<'_, PyAny>) -> PyResult<i64> {
    let (_, read) = rows_from_py(&rows)?;
    Ok(session_total(&read))
}

/// The rows written after `seq`.
#[pyfunction]
#[pyo3(name = "from_seq")]
fn from_seq_py(py: Python<'_>, rows: Bound<'_, PyAny>, seq: i64) -> PyResult<Py<PyAny>> {
    let (held, read) = rows_from_py(&rows)?;
    let keep = from_seq(&read, seq);
    let out = PyList::empty(py);
    for (row, value) in held.into_iter().zip(read.into_iter()) {
        if keep.contains(&value) {
            out.append(row)?;
        }
    }
    Ok(out.into_any().unbind())
}

/// Refuse the mechanism when the scope has it turned off.
#[pyfunction]
#[pyo3(name = "refuse_ledger_when_disabled")]
fn refuse_ledger_when_disabled_py(enabled: bool) -> PyResult<()> {
    refuse_ledger_when_disabled(enabled).map_err(PyValueError::new_err)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "usage_ledger",
        "protocore._native.runtime.usage_ledger",
    )?;
    m.add_class::<PyUsageRow>()?;
    m.add_function(wrap_pyfunction!(append_usage_py, &m)?)?;
    m.add_function(wrap_pyfunction!(session_total_py, &m)?)?;
    m.add_function(wrap_pyfunction!(from_seq_py, &m)?)?;
    m.add_function(wrap_pyfunction!(refuse_ledger_when_disabled_py, &m)?)?;
    Ok(())
}
