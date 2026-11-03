// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.background`: the session work pool as the loop sees
//! it. `AgentRef` and `WorkSpec` are the pin's frozen, slotted dataclasses as
//! native classes (`native_dataclass!`); `TaskRecord`, the pin's mutable one,
//! is the same declarations over a record whose fields take assignment
//! (`mutable.rs`). The `Protocol`s and aliases stay the facade's.
//!
//! The fields are the Python objects a caller gave, as a dataclass keeps them;
//! `kind` is the text `"command"` or `"agent"` (a `Literal`, not an
//! enumeration). What a record's `terminal` and `duration_seconds` answer, how
//! a minted record is made from a spec and how a finished task is described
//! are the crate's rules (`protocore::contracts::background`): the binding
//! reads the Python objects into the crate's values and asks it.

use protocore::contracts::background::{self as core, AgentRef, BackgroundTaskView};
use pyo3::prelude::*;
use pyo3::types::{PyFrozenSet, PyType};

use super::mutable::mutable_dataclass;
use crate::bind::leaves::{add_function, publish_lazy};
use crate::native_dataclass;

const MODULE: &str = "protocore.contracts.background";

native_dataclass!(PyAgentRef, "AgentRef", "protocore.contracts.background");
native_dataclass!(PyWorkSpec, "WorkSpec", "protocore.contracts.background");
mutable_dataclass!(PyTaskRecord, "TaskRecord", "protocore.contracts.background");

/// One line naming what a finished task did, for the agent that reads it.
///
/// A task is read through the attributes the view names, and anything with
/// them is one. A record of plain values (text, an integer or no exit code, a
/// number or no duration) is the crate's to describe; any other shape is
/// worded as the reference words it, each part formatted as an f-string
/// formats it.
#[pyfunction]
fn describe_finished_task(task: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Some(seen) = SeenTask::plain(task)? {
        return Ok(core::describe_finished_task(&seen));
    }
    let py = task.py();
    let shown = |value: &Bound<'_, PyAny>, spec: &str| -> PyResult<String> {
        value.call_method1("__format__", (spec,))?.extract()
    };
    let mut parts = vec![format!(
        "{} [{}]",
        shown(&task.getattr("id")?, "")?,
        shown(&task.getattr("status")?, "")?
    )];
    let label = task.getattr("label")?;
    if label.is_truthy()? {
        parts.push(joined(&label, parts.len())?);
    }
    let agent = task.getattr("agent")?;
    if task.getattr("kind")?.eq("agent")? && !agent.is_none() {
        let name = agent.getattr("name")?;
        if name.is_truthy()? {
            parts.push(format!("agent {}", shown(&name, "")?));
        }
    }
    let error = task.getattr("error")?;
    let exit_code = task.getattr("exit_code")?;
    if error.is_truthy()? {
        parts.push(format!("error: {}", shown(&error, "")?));
    } else if !exit_code.is_none() {
        parts.push(format!("exit {}", shown(&exit_code, "")?));
    }
    let duration = task.getattr("duration_seconds")?;
    if !duration.is_none() {
        parts.push(format!("ran {}s", shown(&duration, ".1f")?));
    }
    let _ = py;
    Ok(parts.join(", "))
}

/// `", ".join(parts)` takes text only.
fn joined(value: &Bound<'_, PyAny>, at: usize) -> PyResult<String> {
    match value.cast::<pyo3::types::PyString>() {
        Ok(text) => Ok(text.to_str()?.to_string()),
        Err(_) => Err(pyo3::exceptions::PyTypeError::new_err(format!(
            "sequence item {at}: expected str instance, {} found",
            value.get_type().name()?
        ))),
    }
}

/// A task of plain values, as the crate's view of it.
struct SeenTask {
    id: String,
    status: String,
    kind: String,
    label: String,
    exit_code: Option<i64>,
    error: String,
    duration_seconds: Option<f64>,
    agent: Option<AgentRef>,
}

impl SeenTask {
    /// `None` when any attribute is not the plain value the crate reads.
    fn plain(task: &Bound<'_, PyAny>) -> PyResult<Option<Self>> {
        fn text(value: Bound<'_, PyAny>) -> Option<String> {
            value
                .cast_exact::<pyo3::types::PyString>()
                .ok()?
                .to_str()
                .ok()
                .map(str::to_string)
        }
        let exit_code = task.getattr("exit_code")?;
        let duration = task.getattr("duration_seconds")?;
        let agent = task.getattr("agent")?;
        let (Some(id), Some(status), Some(kind), Some(label), Some(error)) = (
            text(task.getattr("id")?),
            text(task.getattr("status")?),
            text(task.getattr("kind")?),
            text(task.getattr("label")?),
            text(task.getattr("error")?),
        ) else {
            return Ok(None);
        };
        let exit_code = if exit_code.is_none() {
            None
        } else if exit_code.is_exact_instance_of::<pyo3::types::PyInt>() {
            match exit_code.extract::<i64>() {
                Ok(code) => Some(code),
                Err(_) => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        let duration_seconds = if duration.is_none() {
            None
        } else if duration.is_exact_instance_of::<pyo3::types::PyFloat>() {
            Some(duration.extract::<f64>()?)
        } else {
            return Ok(None);
        };
        let agent = if agent.is_none() {
            None
        } else if let Ok(found) = agent.getattr("name")
            && let Some(name) = text(found)
        {
            Some(AgentRef {
                name,
                child_run_id: String::new(),
            })
        } else {
            return Ok(None);
        };
        Ok(Some(Self {
            id,
            status,
            kind,
            label,
            exit_code,
            error,
            duration_seconds,
            agent,
        }))
    }
}

impl BackgroundTaskView for SeenTask {
    fn id(&self) -> &str {
        &self.id
    }
    fn status(&self) -> &str {
        &self.status
    }
    fn kind(&self) -> &str {
        &self.kind
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code
    }
    fn error(&self) -> &str {
        &self.error
    }
    fn duration_seconds(&self) -> Option<f64> {
        self.duration_seconds
    }
    fn agent(&self) -> Option<&AgentRef> {
        self.agent.as_ref()
    }
}

#[pymethods]
impl PyTaskRecord {
    /// Whether this record will ever report anything again
    /// (`status in BACKGROUND_TERMINAL_STATUSES`: a membership test of a
    /// frozenset, so a status that cannot be hashed is an error).
    #[getter]
    fn terminal(slf: &Bound<'_, Self>) -> PyResult<bool> {
        let status = slf.getattr("status")?;
        if let Ok(text) = status.cast_exact::<pyo3::types::PyString>() {
            return Ok(core::is_terminal_status(text.to_str()?));
        }
        PyFrozenSet::new(slf.py(), core::BACKGROUND_TERMINAL_STATUSES)?.contains(status)
    }

    /// Wall time between start and finish, or `None` while it runs: the
    /// difference as the caller's numbers make it, never below `0.0`
    /// (`max(0.0, finished - started)`: the first argument unless the second
    /// is strictly greater, so an `int` difference stays an `int`).
    #[getter]
    fn duration_seconds<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let started = slf.getattr("started_at")?;
        let finished = slf.getattr("finished_at")?;
        if started.is_none() || finished.is_none() {
            return Ok(py.None().into_bound(py));
        }
        let elapsed = finished.sub(started)?;
        let floor = pyo3::types::PyFloat::new(py, 0.0).into_any();
        if elapsed.gt(&floor)? {
            Ok(elapsed)
        } else {
            Ok(floor)
        }
    }

    /// The record a pool hands back from `launch`.
    #[classmethod]
    fn minted<'py>(
        cls: &Bound<'py, PyType>,
        task_id: Bound<'py, PyAny>,
        spec: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let kwargs = pyo3::types::PyDict::new(py);
        kwargs.set_item("id", task_id)?;
        for (field, from) in [
            ("session_id", "session_id"),
            ("kind", "kind"),
            ("owner_scope", "owner_scope"),
            ("label", "label"),
            ("timeout_seconds", "timeout_seconds"),
            ("expected_seconds", "expected_seconds"),
            ("notify_on_finish", "notify_on_finish"),
            ("tool_call_id", "tool_call_id"),
            ("agent", "agent"),
        ] {
            kwargs.set_item(field, spec.getattr(from)?)?;
        }
        cls.call((), Some(&kwargs))
    }
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    if name != "BACKGROUND_TERMINAL_STATUSES" {
        return Ok(None);
    }
    Ok(Some(
        PyFrozenSet::new(py, core::BACKGROUND_TERMINAL_STATUSES)?
            .into_any()
            .unbind(),
    ))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyAgentRef>()?;
    ns.add_class::<PyWorkSpec>()?;
    ns.add_class::<PyTaskRecord>()?;
    let names: Vec<&'static str> = PyTaskRecord::spec().fields.iter().map(|f| f.name).collect();
    super::mutable::install_fields(&ns.getattr("TaskRecord")?.cast_into()?, &names)?;
    add_function(&ns, MODULE, wrap_pyfunction!(describe_finished_task, &ns)?)?;
    publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
