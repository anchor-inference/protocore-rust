// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyType};

use protocore::runtime::live_control::{
    self, QueuedPrompt, lease_key, placed_body, placed_count, refuse_enqueue,
};

use crate::compat::{json_to_py, py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// One pending steer or follow-up item.
#[pyclass(
    frozen,
    subclass,
    name = "QueuedPrompt",
    module = "protocore.runtime.live_control"
)]
pub(crate) struct PyQueuedPrompt {
    inner: Mutex<QueuedPrompt>,
}

impl PyQueuedPrompt {
    fn read(&self) -> QueuedPrompt {
        self.inner.lock().expect("queued prompt").clone()
    }

    fn wrap(py: Python<'_>, inner: QueuedPrompt) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

fn attachments_from_py(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<serde_json::Value>> {
    let Some(obj) = obj else {
        return Ok(Vec::new());
    };
    if obj.is_none() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for item in obj.try_iter()? {
        out.push(py_to_value(&item?)?);
    }
    Ok(out)
}

#[pymethods]
impl PyQueuedPrompt {
    #[new]
    #[pyo3(signature = (id, kind, text, attachments=None))]
    fn new(
        id: String,
        kind: String,
        text: String,
        attachments: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: Mutex::new(QueuedPrompt {
                id,
                kind,
                text,
                attachments: attachments_from_py(attachments.as_ref())?,
            }),
        })
    }

    #[getter]
    fn id(&self) -> String {
        self.read().id
    }
    #[setter]
    fn set_id(&self, value: String) {
        self.inner.lock().expect("queued prompt").id = value;
    }
    #[getter]
    fn kind(&self) -> String {
        self.read().kind
    }
    #[setter]
    fn set_kind(&self, value: String) {
        self.inner.lock().expect("queued prompt").kind = value;
    }
    #[getter]
    fn text(&self) -> String {
        self.read().text
    }
    #[setter]
    fn set_text(&self, value: String) {
        self.inner.lock().expect("queued prompt").text = value;
    }
    #[getter]
    fn attachments(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .read()
            .attachments
            .iter()
            .map(|item| json_to_py(py, item))
            .collect::<PyResult<_>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }
    #[setter]
    fn set_attachments(&self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.lock().expect("queued prompt").attachments = attachments_from_py(Some(&value))?;
        Ok(())
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (key, value) in self.read().to_map() {
            out.set_item(key, json_to_py(py, &value)?)?;
        }
        Ok(out.into_any().unbind())
    }

    #[classmethod]
    fn from_dict(cls: &Bound<'_, PyType>, raw: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let value = py_to_value(&raw)?;
        let inner = QueuedPrompt::from_value(&value)
            .map_err(|key| PyErr::new::<pyo3::exceptions::PyKeyError, _>(key))?;
        Self::wrap(cls.py(), inner)
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.read() == o.get().read())
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        let item = self.read();
        format!("QueuedPrompt(id={:?}, kind={:?})", item.id, item.kind)
    }
}

/// Build one queued item, minting an id when the caller supplies none.
#[pyfunction]
#[pyo3(signature = (kind, text, *, attachments=None, item_id=None))]
fn new_queued_prompt(
    py: Python<'_>,
    kind: String,
    text: String,
    attachments: Option<Bound<'_, PyAny>>,
    item_id: Option<String>,
) -> PyResult<Py<PyQueuedPrompt>> {
    let id = item_id
        .unwrap_or_else(|| format!("q_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]));
    PyQueuedPrompt::wrap(
        py,
        QueuedPrompt {
            id,
            kind,
            text,
            attachments: attachments_from_py(attachments.as_ref())?,
        },
    )
}

fn queue_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Vec<Py<PyAny>>> {
    let mut out = Vec::new();
    for item in obj.try_iter()? {
        out.push(item?.unbind());
    }
    Ok(out)
}

/// Append the item when it is under the caps, and refuse it when it is not.
#[pyfunction]
fn enqueue(
    py: Python<'_>,
    queue: Bound<'_, PyAny>,
    item: Bound<'_, PyAny>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let held = queue_from_py(&queue)?;
    let text: String = item.getattr("text")?.extract()?;
    refuse_enqueue(held.len(), &text, &snapshot_from_py(&rc)?).map_err(PyValueError::new_err)?;
    let out = PyList::empty(py);
    for existing in held {
        out.append(existing)?;
    }
    out.append(item)?;
    Ok(out.into_any().unbind())
}

/// Split the queue into what this turn places and what stays behind.
#[pyfunction]
fn place_items(py: Python<'_>, queue: Bound<'_, PyAny>, mode: &str) -> PyResult<Py<PyAny>> {
    let held = queue_from_py(&queue)?;
    let taken = placed_count(held.len(), mode);
    let placed = PyList::empty(py);
    let remaining = PyList::empty(py);
    for (index, item) in held.into_iter().enumerate() {
        if index < taken {
            placed.append(item)?;
        } else {
            remaining.append(item)?;
        }
    }
    Ok(
        pyo3::types::PyTuple::new(py, [placed.into_any(), remaining.into_any()])?
            .into_any()
            .unbind(),
    )
}

/// Join the placed items into one user message, or into nothing.
#[pyfunction]
fn placed_as_user_message(py: Python<'_>, items: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mut texts = Vec::new();
    for item in items.try_iter()? {
        texts.push(item?.getattr("text")?.extract::<String>()?);
    }
    let Some(body) = placed_body(&texts) else {
        return Ok(py.None());
    };
    let types = py.import("protocore.contracts.types")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("role", types.getattr("MessageRole")?.getattr("user")?)?;
    kwargs.set_item(
        "content_blocks",
        PyList::new(py, [types.getattr("TextBlock")?.call1((body,))?])?,
    )?;
    Ok(types.getattr("Message")?.call((), Some(&kwargs))?.unbind())
}

/// Refuse a live control choice that would turn thinking off in deep mode.
#[pyfunction]
#[pyo3(name = "validate_thinking_for_mode")]
fn validate_thinking_for_mode_py(run_mode: &str, thinking_enabled: bool) -> PyResult<()> {
    live_control::validate_thinking_for_mode(run_mode, thinking_enabled)
        .map_err(PyValueError::new_err)
}

/// The key one lane's lease is held under.
#[pyfunction]
#[pyo3(name = "lease_key")]
fn lease_key_py(scope_id: &str, session_id: &str, lane: &str) -> String {
    lease_key(scope_id, session_id, lane)
}

/// Drain the steer and follow-up queues and hand their texts back.
///
/// The shipped cancel helper: an HTTP cancel, a stop on the loop and the
/// composer restore path all call this rather than copying the lists.
#[pyfunction]
pub(crate) fn restore_queued_prompts(
    py: Python<'_>,
    engine: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let out = PyList::empty(py);
    for name in ["_steer_queue", "_follow_up_queue"] {
        let held = match engine.getattr(name) {
            Ok(value) if !value.is_none() => value,
            _ => continue,
        };
        for item in held.try_iter()? {
            let item = item?;
            let text: String = match item.cast::<PyDict>() {
                Ok(mapping) => match mapping.get_item("text")? {
                    Some(value) if !value.is_none() => value.str()?.to_string_lossy().into_owned(),
                    _ => String::new(),
                },
                Err(_) => match item.getattr("text") {
                    Ok(value) if !value.is_none() => value.str()?.to_string_lossy().into_owned(),
                    _ => String::new(),
                },
            };
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.append(trimmed)?;
            }
        }
    }
    engine.setattr("_steer_queue", PyList::empty(py))?;
    engine.setattr("_follow_up_queue", PyList::empty(py))?;
    Ok(out.into_any().unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "live_control",
        "protocore._native.runtime.live_control",
    )?;
    m.add_class::<PyQueuedPrompt>()?;
    m.add_function(wrap_pyfunction!(new_queued_prompt, &m)?)?;
    m.add_function(wrap_pyfunction!(enqueue, &m)?)?;
    m.add_function(wrap_pyfunction!(place_items, &m)?)?;
    m.add_function(wrap_pyfunction!(placed_as_user_message, &m)?)?;
    m.add_function(wrap_pyfunction!(validate_thinking_for_mode_py, &m)?)?;
    m.add_function(wrap_pyfunction!(lease_key_py, &m)?)?;
    m.add_function(wrap_pyfunction!(restore_queued_prompts, &m)?)?;
    Ok(())
}
