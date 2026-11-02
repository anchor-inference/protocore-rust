// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use indexmap::IndexMap;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};
use serde_json::Value;

use protocore::runtime::typed_hooks::{self as hooks, HookOutcome, PUBLISHED_HOOKS};

use crate::compat::{json_to_py, py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// What a hook decided.
#[pyclass(
    frozen,
    subclass,
    name = "HookOutcome",
    module = "protocore.runtime.typed_hooks"
)]
pub(crate) struct PyHookOutcome {
    inner: Mutex<HookOutcome>,
}

impl PyHookOutcome {
    fn read(&self) -> HookOutcome {
        self.inner.lock().expect("hook outcome").clone()
    }

    fn wrap(py: Python<'_>, inner: HookOutcome) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

fn mapping_of(value: Option<Bound<'_, PyAny>>) -> PyResult<Option<IndexMap<String, Value>>> {
    Ok(match value {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => match py_to_value(&obj)? {
            Value::Object(map) => Some(map.into_iter().collect()),
            _ => None,
        },
    })
}

#[pymethods]
impl PyHookOutcome {
    #[new]
    #[pyo3(signature = (decision, reason=String::new(), rewrite=None, approval_token=None))]
    fn new(
        decision: String,
        reason: String,
        rewrite: Option<Bound<'_, PyAny>>,
        approval_token: Option<String>,
    ) -> PyResult<Self> {
        Ok(Self {
            inner: Mutex::new(HookOutcome {
                decision,
                reason,
                rewrite: mapping_of(rewrite)?,
                approval_token,
            }),
        })
    }

    #[getter]
    fn decision(&self) -> String {
        self.read().decision
    }
    #[setter]
    fn set_decision(&self, value: String) {
        self.inner.lock().expect("hook outcome").decision = value;
    }
    #[getter]
    fn reason(&self) -> String {
        self.read().reason
    }
    #[setter]
    fn set_reason(&self, value: String) {
        self.inner.lock().expect("hook outcome").reason = value;
    }
    #[getter]
    fn rewrite(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.read().rewrite {
            None => Ok(py.None()),
            Some(map) => json_to_py(py, &Value::Object(map.into_iter().collect())),
        }
    }
    #[setter]
    fn set_rewrite(&self, value: Option<Bound<'_, PyAny>>) -> PyResult<()> {
        self.inner.lock().expect("hook outcome").rewrite = mapping_of(value)?;
        Ok(())
    }
    #[getter]
    fn approval_token(&self) -> Option<String> {
        self.read().approval_token
    }
    #[setter]
    fn set_approval_token(&self, value: Option<String>) {
        self.inner.lock().expect("hook outcome").approval_token = value;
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
        let outcome = self.read();
        format!(
            "HookOutcome(decision={:?}, reason={:?})",
            outcome.decision, outcome.reason
        )
    }
}

/// The handlers the host registered, by name.
///
/// The handlers themselves stay the caller's own callables: a hook is host
/// code, and holding the object it registered is what lets it be called.
#[pyclass(
    frozen,
    subclass,
    name = "HookRegistry",
    module = "protocore.runtime.typed_hooks"
)]
pub(crate) struct PyHookRegistry {
    handlers: Mutex<IndexMap<String, Vec<Py<PyAny>>>>,
}

#[pymethods]
impl PyHookRegistry {
    #[new]
    fn new() -> Self {
        let mut handlers: IndexMap<String, Vec<Py<PyAny>>> = IndexMap::new();
        for name in PUBLISHED_HOOKS {
            handlers.insert(name.to_string(), Vec::new());
        }
        Self {
            handlers: Mutex::new(handlers),
        }
    }

    fn register(&self, name: &str, handler: Py<PyAny>) -> PyResult<()> {
        if !hooks::is_published(name) {
            return Err(PyValueError::new_err("unknown_hook"));
        }
        self.handlers
            .lock()
            .expect("hook registry")
            .entry(name.to_string())
            .or_default()
            .push(handler);
        Ok(())
    }

    fn names(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let held = self.handlers.lock().expect("hook registry");
        let named: Vec<&String> = held
            .iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(name, _)| name)
            .collect();
        Ok(PyList::new(py, named)?.into_any().unbind())
    }

    /// The handlers registered under one name, in registration order.
    #[getter(_handlers)]
    fn handlers_attr(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let held = self.handlers.lock().expect("hook registry");
        let out = PyDict::new(py);
        for (name, items) in held.iter() {
            let listed = PyList::empty(py);
            for handler in items {
                listed.append(handler.bind(py))?;
            }
            out.set_item(name, listed)?;
        }
        Ok(out.into_any().unbind())
    }
}

/// Refuse to work with typed hooks while they are switched off.
#[pyfunction]
#[pyo3(name = "refuse_hooks_when_disabled")]
fn refuse_hooks_when_disabled_py(enabled: bool) -> PyResult<()> {
    hooks::refuse_hooks_when_disabled(enabled).map_err(PyValueError::new_err)
}

/// Run every handler registered under `name` and report the verdict.
///
/// A refusal or a request for approval ends the dispatch at once; a rewrite is
/// carried and may be superseded by a later handler's. Anything a handler
/// returns that is not a verdict is ignored.
#[pyfunction]
#[pyo3(name = "dispatch_hook")]
fn dispatch_hook_py(
    py: Python<'_>,
    registry: Bound<'_, PyAny>,
    name: &str,
    payload: Bound<'_, PyAny>,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyHookOutcome>> {
    let constants = snapshot_from_py(&rc)?;
    if !constants.typed_hooks_enabled {
        return PyHookOutcome::wrap(py, HookOutcome::allow());
    }
    if !hooks::is_published(name) {
        return Err(PyValueError::new_err("unknown_hook"));
    }
    let held = registry
        .cast::<PyHookRegistry>()
        .map_err(|_| PyValueError::new_err("expected a HookRegistry"))?;
    let handlers: Vec<Py<PyAny>> = held
        .get()
        .handlers
        .lock()
        .expect("hook registry")
        .get(name)
        .map(|items| items.iter().map(|item| item.clone_ref(py)).collect())
        .unwrap_or_default();
    let mut outcome = HookOutcome::allow();
    for handler in handlers {
        let result = handler.bind(py).call1((payload.clone(),))?;
        let Ok(verdict) = result.cast::<PyHookOutcome>() else {
            continue;
        };
        let verdict = verdict.get().read();
        if verdict.is_final() {
            return PyHookOutcome::wrap(py, verdict);
        }
        if verdict.is_rewrite() {
            outcome = verdict;
        }
    }
    PyHookOutcome::wrap(py, outcome)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "typed_hooks",
        "protocore._native.runtime.typed_hooks",
    )?;
    m.add("PUBLISHED_HOOKS", PyTuple::new(m.py(), PUBLISHED_HOOKS)?)?;
    m.add_class::<PyHookOutcome>()?;
    m.add_class::<PyHookRegistry>()?;
    m.add_function(wrap_pyfunction!(refuse_hooks_when_disabled_py, &m)?)?;
    m.add_function(wrap_pyfunction!(dispatch_hook_py, &m)?)?;
    Ok(())
}
