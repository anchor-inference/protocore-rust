// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};

use protocore::runtime::lanes::{Lane, MAIN, main_lane, refuse_create, refuse_lanes_when_disabled, reviewer_blocks_main};

use crate::compat::{json_to_py, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// One named lane and its position in the shared history.
#[pyclass(frozen, subclass, name = "Lane", module = "protocore.runtime.lanes")]
pub(crate) struct PyLane {
    inner: Mutex<Lane>,
}

impl PyLane {
    pub(crate) fn read(&self) -> Lane {
        self.inner.lock().expect("lane").clone()
    }

    pub(crate) fn wrap(py: Python<'_>, inner: Lane) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

fn lanes_from_py(obj: &Bound<'_, PyAny>) -> PyResult<(Vec<Py<PyLane>>, Vec<Lane>)> {
    let mut held = Vec::new();
    let mut read = Vec::new();
    for item in obj.try_iter()? {
        let item = item?;
        let own = item
            .cast::<PyLane>()
            .map_err(|_| PyValueError::new_err("expected a Lane"))?;
        read.push(own.get().read());
        held.push(own.clone().unbind());
    }
    Ok((held, read))
}

#[pymethods]
impl PyLane {
    #[new]
    #[pyo3(signature = (lane_id, cursor, model, toolset, locked_by=None, diverged=false))]
    fn new(
        lane_id: String,
        cursor: i64,
        model: String,
        toolset: Vec<String>,
        locked_by: Option<String>,
        diverged: bool,
    ) -> Self {
        Self {
            inner: Mutex::new(Lane {
                lane_id,
                cursor,
                model,
                toolset,
                locked_by,
                diverged,
            }),
        }
    }

    #[getter]
    fn lane_id(&self) -> String {
        self.read().lane_id
    }
    #[setter]
    fn set_lane_id(&self, value: String) {
        self.inner.lock().expect("lane").lane_id = value;
    }
    #[getter]
    fn cursor(&self) -> i64 {
        self.read().cursor
    }
    #[setter]
    fn set_cursor(&self, value: i64) {
        self.inner.lock().expect("lane").cursor = value;
    }
    #[getter]
    fn model(&self) -> String {
        self.read().model
    }
    #[setter]
    fn set_model(&self, value: String) {
        self.inner.lock().expect("lane").model = value;
    }
    #[getter]
    fn toolset(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, self.read().toolset)?.into_any().unbind())
    }
    #[setter]
    fn set_toolset(&self, value: Vec<String>) {
        self.inner.lock().expect("lane").toolset = value;
    }
    #[getter]
    fn locked_by(&self) -> Option<String> {
        self.read().locked_by
    }
    #[setter]
    fn set_locked_by(&self, value: Option<String>) {
        self.inner.lock().expect("lane").locked_by = value;
    }
    #[getter]
    fn diverged(&self) -> bool {
        self.read().diverged
    }
    #[setter]
    fn set_diverged(&self, value: bool) {
        self.inner.lock().expect("lane").diverged = value;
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
        let lane = self.read();
        format!(
            "Lane(lane_id={:?}, cursor={}, locked_by={:?}, diverged={})",
            lane.lane_id, lane.cursor, lane.locked_by, lane.diverged
        )
    }
}

/// Prepend the main lane when the collection does not already carry it.
#[pyfunction]
#[pyo3(name = "ensure_main", signature = (lanes, *, model=String::new(), toolset=Vec::new()))]
fn ensure_main_py(
    py: Python<'_>,
    lanes: Bound<'_, PyAny>,
    model: String,
    toolset: Vec<String>,
) -> PyResult<Py<PyAny>> {
    let (held, read) = lanes_from_py(&lanes)?;
    let out = PyList::empty(py);
    if !read.iter().any(|lane| lane.lane_id == MAIN) {
        out.append(PyLane::wrap(py, main_lane(&model, toolset))?)?;
    }
    for lane in held {
        out.append(lane)?;
    }
    Ok(out.into_any().unbind())
}

/// Add one named lane, refusing a duplicate and a full session.
#[pyfunction]
#[pyo3(name = "create_lane", signature = (lanes, *, lane_id, cursor, model, toolset, rc))]
#[allow(clippy::too_many_arguments)]
fn create_lane_py(
    py: Python<'_>,
    lanes: Bound<'_, PyAny>,
    lane_id: String,
    cursor: i64,
    model: String,
    toolset: Vec<String>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let snapshot = snapshot_from_py(&rc)?;
    refuse_lanes_when_disabled(snapshot.lanes_enabled).map_err(PyValueError::new_err)?;
    let current = ensure_main_py(py, lanes, model.clone(), toolset.clone())?;
    let current = current.bind(py);
    let (held, read) = lanes_from_py(current)?;
    refuse_create(&read, &lane_id, snapshot.lanes_max_per_session)
        .map_err(PyValueError::new_err)?;
    let out = PyList::empty(py);
    for lane in held {
        out.append(lane)?;
    }
    out.append(PyLane::wrap(
        py,
        Lane {
            lane_id,
            cursor,
            model,
            toolset,
            locked_by: None,
            diverged: false,
        },
    )?)?;
    Ok(out.into_any().unbind())
}

/// Take the exclusive lock on one lane for `owner`.
#[pyfunction]
#[pyo3(name = "acquire_lane")]
fn acquire_lane_py(
    py: Python<'_>,
    lanes: Bound<'_, PyAny>,
    lane_id: &str,
    owner: &str,
) -> PyResult<Py<PyAny>> {
    let (held, _) = lanes_from_py(&lanes)?;
    let out = PyList::empty(py);
    let mut found = false;
    for lane in held {
        let bound = lane.bind(py);
        let matches = bound.get().read().lane_id == lane_id;
        if matches {
            found = true;
            let mut inner = bound.get().inner.lock().expect("lane");
            if let Some(existing) = &inner.locked_by {
                if !existing.is_empty() && existing != owner {
                    return Err(PyValueError::new_err("lane_locked"));
                }
            }
            inner.locked_by = Some(owner.to_string());
        }
        out.append(lane)?;
    }
    if !found {
        return Err(PyValueError::new_err("unknown_lane"));
    }
    Ok(out.into_any().unbind())
}

/// Release the lock `owner` holds on one lane.
#[pyfunction]
#[pyo3(name = "release_lane")]
fn release_lane_py(
    py: Python<'_>,
    lanes: Bound<'_, PyAny>,
    lane_id: &str,
    owner: &str,
) -> PyResult<Py<PyAny>> {
    let (held, _) = lanes_from_py(&lanes)?;
    for lane in &held {
        let bound = lane.bind(py);
        let mut inner = bound.get().inner.lock().expect("lane");
        if inner.lane_id == lane_id && inner.locked_by.as_deref() == Some(owner) {
            inner.locked_by = None;
        }
    }
    Ok(lanes.unbind())
}

/// Mark one lane as diverged from main.
#[pyfunction]
#[pyo3(name = "mark_diverged")]
fn mark_diverged_py(
    py: Python<'_>,
    lanes: Bound<'_, PyAny>,
    lane_id: &str,
) -> PyResult<Py<PyAny>> {
    let (held, _) = lanes_from_py(&lanes)?;
    for lane in &held {
        let bound = lane.bind(py);
        let mut inner = bound.get().inner.lock().expect("lane");
        if inner.lane_id == lane_id {
            inner.diverged = true;
        }
    }
    Ok(lanes.unbind())
}

/// Refuse the mechanism when the scope has it turned off.
#[pyfunction]
#[pyo3(name = "refuse_lanes_when_disabled")]
fn refuse_lanes_when_disabled_py(enabled: bool) -> PyResult<()> {
    refuse_lanes_when_disabled(enabled).map_err(PyValueError::new_err)
}

/// A reviewer lane that diverged must not still hold main's lock.
#[pyfunction]
#[pyo3(name = "reviewer_blocks_main")]
fn reviewer_blocks_main_py(lanes: Bound<'_, PyAny>) -> PyResult<bool> {
    let (_, read) = lanes_from_py(&lanes)?;
    Ok(reviewer_blocks_main(&read))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "lanes", "protocore._native.runtime.lanes")?;
    m.add("MAIN", MAIN)?;
    m.add_class::<PyLane>()?;
    m.add_function(wrap_pyfunction!(ensure_main_py, &m)?)?;
    m.add_function(wrap_pyfunction!(create_lane_py, &m)?)?;
    m.add_function(wrap_pyfunction!(acquire_lane_py, &m)?)?;
    m.add_function(wrap_pyfunction!(release_lane_py, &m)?)?;
    m.add_function(wrap_pyfunction!(mark_diverged_py, &m)?)?;
    m.add_function(wrap_pyfunction!(refuse_lanes_when_disabled_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reviewer_blocks_main_py, &m)?)?;
    Ok(())
}
