// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PyType};
use uuid::Uuid;

use protocore::runtime::background::{
    self as background, ADOPT_ADOPT, ADOPT_CONTINUE, ADOPT_KILL_CANCEL, ADOPT_KILL_DISABLED,
    ADOPT_KILL_POOL_FULL, ERROR_BACKGROUND_DISABLED, ERROR_POOL_FULL, REASON_MISSING_HANDLE,
    REASON_REAP_IDENTITY_MISMATCH, REASON_REAPED, REASON_STOPPED, REASON_WORKER_DEAD,
    STATUS_ORPHANED, STATUS_QUEUED, STATUS_RUNNING, STATUS_STOPPED, TERMINAL_STATUSES,
};

use crate::compat::register_submodule;
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::coroutine::{NativeCoroutine, Settled, Shared, await_py, shared};

/// One session-scoped background command.
#[pyclass(
    subclass,
    name = "BackgroundTask",
    module = "protocore.runtime.background"
)]
pub(crate) struct PyBackgroundTask {
    #[pyo3(get, set)]
    id: String,
    #[pyo3(get, set)]
    session_id: String,
    #[pyo3(get, set)]
    tenant_id: String,
    #[pyo3(get, set)]
    command: String,
    #[pyo3(get, set)]
    status: String,
    #[pyo3(get, set)]
    notify_on_finish: bool,
    /// Kept as the caller's own value: the record validates nothing, and a
    /// host that stores something other than a number here reads it back
    /// unchanged.
    #[pyo3(get, set)]
    expected_seconds: Py<PyAny>,
    #[pyo3(get, set)]
    timeout_seconds: i64,
    #[pyo3(get, set)]
    output: String,
    #[pyo3(get, set)]
    worker_id: String,
    #[pyo3(get, set)]
    pid: Py<PyAny>,
    #[pyo3(get, set)]
    start_token: String,
    #[pyo3(get, set)]
    adopted: bool,
    #[pyo3(get, set)]
    reason: String,
}

fn optional_int(value: &Py<PyAny>, py: Python<'_>) -> Option<i64> {
    value.bind(py).extract().ok()
}

#[pymethods]
impl PyBackgroundTask {
    #[new]
    #[pyo3(signature = (
        id,
        session_id,
        tenant_id,
        command,
        status,
        notify_on_finish = false,
        expected_seconds = None,
        timeout_seconds = 900,
        output = String::new(),
        worker_id = String::new(),
        pid = None,
        start_token = String::new(),
        adopted = false,
        reason = String::new(),
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        id: String,
        session_id: String,
        tenant_id: String,
        command: String,
        status: String,
        notify_on_finish: bool,
        expected_seconds: Option<Py<PyAny>>,
        timeout_seconds: i64,
        output: String,
        worker_id: String,
        pid: Option<Py<PyAny>>,
        start_token: String,
        adopted: bool,
        reason: String,
    ) -> Self {
        Self {
            id,
            session_id,
            tenant_id,
            command,
            status,
            notify_on_finish,
            expected_seconds: expected_seconds.unwrap_or_else(|| py.None()),
            timeout_seconds,
            output,
            worker_id,
            pid: pid.unwrap_or_else(|| py.None()),
            start_token,
            adopted,
            reason,
        }
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let out = PyDict::new(py);
        out.set_item("id", &self.id)?;
        out.set_item("session_id", &self.session_id)?;
        out.set_item("tenant_id", &self.tenant_id)?;
        out.set_item("command", &self.command)?;
        out.set_item("status", &self.status)?;
        out.set_item("notify_on_finish", self.notify_on_finish)?;
        out.set_item("expected_seconds", &self.expected_seconds)?;
        out.set_item("timeout_seconds", self.timeout_seconds)?;
        out.set_item("output", &self.output)?;
        out.set_item("worker_id", &self.worker_id)?;
        out.set_item("pid", &self.pid)?;
        out.set_item("start_token", &self.start_token)?;
        out.set_item("adopted", self.adopted)?;
        out.set_item("reason", &self.reason)?;
        Ok(out.unbind())
    }

    /// Read a task back off a mapping, filling in whatever it left out.
    #[classmethod]
    fn from_dict(cls: &Bound<'_, PyType>, raw: Bound<'_, PyAny>) -> PyResult<Self> {
        let py = cls.py();
        let text = |key: &str| -> PyResult<String> {
            let value = raw.call_method1("get", (key,))?;
            if value.is_truthy()? {
                value.str()?.extract()
            } else {
                Ok(String::new())
            }
        };
        let held =
            |key: &str| -> PyResult<Py<PyAny>> { Ok(raw.call_method1("get", (key,))?.unbind()) };
        let timeout = raw.call_method1("get", ("timeout_seconds",))?;
        let timeout_seconds: i64 = if timeout.is_truthy()? {
            timeout.extract()?
        } else {
            900
        };
        let status = raw.call_method1("get", ("status",))?;
        let status: String = if status.is_truthy()? {
            status.extract()?
        } else {
            STATUS_QUEUED.to_string()
        };
        Ok(Self {
            id: raw.get_item("id")?.str()?.extract()?,
            session_id: text("session_id")?,
            tenant_id: text("tenant_id")?,
            command: text("command")?,
            status,
            notify_on_finish: raw
                .call_method1("get", ("notify_on_finish",))?
                .is_truthy()?,
            expected_seconds: held("expected_seconds")?,
            timeout_seconds,
            output: text("output")?,
            worker_id: text("worker_id")?,
            pid: held("pid")?,
            start_token: text("start_token")?,
            adopted: raw.call_method1("get", ("adopted",))?.is_truthy()?,
            reason: text("reason")?,
        })
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "BackgroundTask(id={:?}, session_id={:?}, tenant_id={:?}, command={:?}, \
status={:?}, notify_on_finish={}, expected_seconds={}, timeout_seconds={}, \
output={:?}, worker_id={:?}, pid={}, start_token={:?}, adopted={}, reason={:?})",
            self.id,
            self.session_id,
            self.tenant_id,
            self.command,
            self.status,
            if self.notify_on_finish {
                "True"
            } else {
                "False"
            },
            self.expected_seconds.bind(py).repr()?,
            self.timeout_seconds,
            self.output,
            self.worker_id,
            self.pid.bind(py).repr()?,
            self.start_token,
            if self.adopted { "True" } else { "False" },
            self.reason,
        ))
    }

    fn __eq__(&self, py: Python<'_>, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        let own = own.borrow();
        Ok(self.id == own.id
            && self.session_id == own.session_id
            && self.tenant_id == own.tenant_id
            && self.command == own.command
            && self.status == own.status
            && self.notify_on_finish == own.notify_on_finish
            && self
                .expected_seconds
                .bind(py)
                .eq(own.expected_seconds.bind(py))?
            && self.timeout_seconds == own.timeout_seconds
            && self.output == own.output
            && self.worker_id == own.worker_id
            && self.pid.bind(py).eq(own.pid.bind(py))?
            && self.start_token == own.start_token
            && self.adopted == own.adopted
            && self.reason == own.reason)
    }
}

/// A fresh identifier for one background command.
#[pyfunction]
#[pyo3(name = "new_task_id")]
fn new_task_id_py() -> String {
    format!("bg_{}", &Uuid::new_v4().simple().to_string()[..10])
}

/// Resolve the hard timeout; never past the configured ceiling.
#[pyfunction]
#[pyo3(
    name = "compute_hard_timeout_seconds",
    signature = (*, explicit, expected_seconds, rc)
)]
fn compute_hard_timeout_seconds_py(
    explicit: Option<i64>,
    expected_seconds: Option<i64>,
    rc: Bound<'_, PyAny>,
) -> PyResult<i64> {
    Ok(background::compute_hard_timeout_seconds(
        explicit,
        expected_seconds,
        &snapshot_from_py(&rc)?,
    ))
}

/// Refuse a wake when wakes are switched off.
#[pyfunction]
#[pyo3(
    name = "refuse_notify_when_disabled",
    signature = (*, enabled, notify_on_finish)
)]
fn refuse_notify_when_disabled_py(enabled: bool, notify_on_finish: bool) -> PyResult<()> {
    if background::notify_refused(enabled, notify_on_finish) {
        return Err(PyValueError::new_err(ERROR_BACKGROUND_DISABLED));
    }
    Ok(())
}

fn statuses_of(tasks: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let mut out = Vec::new();
    for item in tasks.try_iter()? {
        out.push(item?.getattr("status")?.extract()?);
    }
    Ok(out)
}

/// How many of these tasks are still in flight.
#[pyfunction]
#[pyo3(name = "running_count")]
fn running_count_py(tasks: Bound<'_, PyAny>) -> PyResult<usize> {
    Ok(background::running_count(&statuses_of(&tasks)?))
}

/// True when the session already has as many in flight as it may.
#[pyfunction]
#[pyo3(name = "pool_is_full")]
fn pool_is_full_py(tasks: Bound<'_, PyAny>, rc: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(background::pool_is_full(
        &statuses_of(&tasks)?,
        &snapshot_from_py(&rc)?,
    ))
}

/// Decide what becomes of a foreground command that outlived its window.
#[pyfunction]
#[pyo3(
    name = "decide_foreground",
    signature = (
        *,
        background_enabled,
        adopt_enabled,
        elapsed_seconds,
        timeout_seconds,
        cancelled,
        pool_full,
    )
)]
fn decide_foreground_py(
    background_enabled: bool,
    adopt_enabled: bool,
    elapsed_seconds: f64,
    timeout_seconds: f64,
    cancelled: bool,
    pool_full: bool,
) -> &'static str {
    background::decide_foreground(
        background_enabled,
        adopt_enabled,
        elapsed_seconds,
        timeout_seconds,
        cancelled,
        pool_full,
    )
}

/// What the model is shown when its command was adopted rather than killed.
#[pyfunction]
#[pyo3(name = "adopt_notice")]
fn adopt_notice_py(task_id: &str, output_so_far: &str, rc: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(background::adopt_notice(
        task_id,
        output_so_far,
        &snapshot_from_py(&rc)?,
    ))
}

/// Read the tasks on a dead worker as orphaned, without rewriting them.
///
/// A new record is built for each, so a caller still holding the old one still
/// sees what it was holding.
#[pyfunction]
#[pyo3(name = "mark_orphaned_on_worker_death")]
fn mark_orphaned_on_worker_death_py(
    py: Python<'_>,
    tasks: Bound<'_, PyAny>,
    dead_worker_id: &str,
) -> PyResult<Py<PyList>> {
    let out = PyList::empty(py);
    for item in tasks.try_iter()? {
        let task = item?;
        let worker_id: String = task.getattr("worker_id")?.extract()?;
        let status: String = task.getattr("status")?.extract()?;
        if background::orphaned_by_worker_death(&worker_id, &status, dead_worker_id) {
            let raw = task.call_method0("to_dict")?;
            raw.set_item("status", STATUS_ORPHANED)?;
            raw.set_item("reason", REASON_WORKER_DEAD)?;
            let cls = py
                .import("protocore._native.runtime.background")?
                .getattr("BackgroundTask")?;
            out.append(cls.call((), Some(raw.cast::<PyDict>()?))?)?;
        } else {
            out.append(task)?;
        }
    }
    Ok(out.unbind())
}

/// Refuse to signal a reused pid that is no longer our process group.
#[pyfunction]
#[pyo3(
    name = "reap_is_safe",
    signature = (*, recorded_pid, recorded_start_token, live_pid, live_start_token)
)]
fn reap_is_safe_py(
    recorded_pid: Option<i64>,
    recorded_start_token: &str,
    live_pid: Option<i64>,
    live_start_token: &str,
) -> bool {
    background::reap_is_safe(
        recorded_pid,
        recorded_start_token,
        live_pid,
        live_start_token,
    )
}

/// Which finished tasks share one wake turn, or none at all.
#[pyfunction]
#[pyo3(name = "collect_wake", signature = (finished, *, shutting_down, wakes_used, rc))]
fn collect_wake_py(
    py: Python<'_>,
    finished: Bound<'_, PyAny>,
    shutting_down: bool,
    wakes_used: i64,
    rc: Bound<'_, PyAny>,
) -> PyResult<Py<PyList>> {
    let mut rows: Vec<(String, bool)> = Vec::new();
    for item in finished.try_iter()? {
        let task = item?;
        rows.push((
            task.getattr("id")?.extract()?,
            task.getattr("notify_on_finish")?.is_truthy()?,
        ));
    }
    Ok(PyList::new(
        py,
        background::collect_wake(&rows, shutting_down, wakes_used, &snapshot_from_py(&rc)?),
    )?
    .unbind())
}

/// Keep the last of the output, measured in bytes.
#[pyfunction]
#[pyo3(name = "clip_output")]
fn clip_output_py(raw: &str, rc: Bound<'_, PyAny>) -> PyResult<String> {
    Ok(background::clip_output(raw, &snapshot_from_py(&rc)?))
}

/// A stand-in for a sandbox process group, for a caller that scripts one.
#[pyclass(
    subclass,
    name = "FakeHandle",
    module = "protocore.runtime.background",
    dict
)]
pub(crate) struct PyFakeHandle {
    #[pyo3(get, set)]
    pid: Py<PyAny>,
    #[pyo3(get, set)]
    start_token: String,
    #[pyo3(get, set)]
    worker_id: String,
    #[pyo3(get, set)]
    status: String,
    #[pyo3(get, set)]
    output: String,
    #[pyo3(get, set)]
    killed: bool,
}

#[pymethods]
impl PyFakeHandle {
    #[new]
    #[pyo3(signature = (pid, start_token, worker_id = "worker-a".to_string()))]
    fn new(py: Python<'_>, pid: Py<PyAny>, start_token: String, worker_id: String) -> Self {
        let _ = py;
        Self {
            pid,
            start_token,
            worker_id,
            status: STATUS_RUNNING.to_string(),
            output: String::new(),
            killed: false,
        }
    }

    fn kill_group(&mut self, py: Python<'_>) -> PyResult<Py<Settled>> {
        self.killed = true;
        self.status = STATUS_STOPPED.to_string();
        Settled::value(py, py.None())
    }

    fn snapshot(&self, py: Python<'_>) -> PyResult<Py<Settled>> {
        let pair = (self.status.as_str(), self.output.as_str()).into_pyobject(py)?;
        Settled::value(py, pair.into_any().unbind())
    }

    /// Finish the handle the way a scripted run says it finished.
    ///
    /// Output that says nothing does not overwrite output that said something,
    /// so a caller can set the output and then finish without repeating it.
    #[pyo3(signature = (status, output = String::new()))]
    fn finish(&mut self, status: String, output: String) {
        self.status = status;
        if !output.is_empty() {
            self.output = output;
        }
    }
}

/// A runner a caller can finish and kill without a real subprocess.
#[pyclass(
    subclass,
    name = "FakeRunner",
    module = "protocore.runtime.background",
    dict
)]
pub(crate) struct PyFakeRunner {
    #[pyo3(get, set)]
    handles: Py<PyAny>,
    #[pyo3(get, set)]
    spawned: Py<PyAny>,
    #[pyo3(get, set)]
    _next_pid: i64,
    #[pyo3(get, set)]
    worker_id: String,
}

#[pymethods]
impl PyFakeRunner {
    #[new]
    fn new(py: Python<'_>) -> Self {
        Self {
            handles: PyDict::new(py).into_any().unbind(),
            spawned: PyList::empty(py).into_any().unbind(),
            _next_pid: 1000,
            worker_id: "worker-a".to_string(),
        }
    }

    #[pyo3(signature = (command, *, timeout_seconds, session_id, tenant_id))]
    fn spawn(
        &mut self,
        py: Python<'_>,
        command: String,
        timeout_seconds: i64,
        session_id: String,
        tenant_id: String,
    ) -> PyResult<Py<Settled>> {
        let _ = (timeout_seconds, session_id, tenant_id);
        self._next_pid += 1;
        let handle = Py::new(
            py,
            PyFakeHandle {
                pid: self._next_pid.into_pyobject(py)?.into_any().unbind(),
                start_token: format!("st-{}", self._next_pid),
                worker_id: self.worker_id.clone(),
                status: STATUS_RUNNING.to_string(),
                output: String::new(),
                killed: false,
            },
        )?;
        self.handles
            .bind(py)
            .set_item(command.as_str(), handle.clone_ref(py))?;
        self.spawned.bind(py).call_method1("append", (command,))?;
        Settled::value(py, handle.into_any())
    }
}

/// The pool: records that are persisted before anything is emitted, and a
/// runner. Never a fork in the loop's own process.
#[pyclass(
    subclass,
    name = "BackgroundPool",
    module = "protocore.runtime.background",
    dict
)]
pub(crate) struct PyBackgroundPool {
    #[pyo3(get, set)]
    runner: Py<PyAny>,
    #[pyo3(get, set)]
    rc: Py<PyAny>,
    #[pyo3(get, set)]
    tasks: Py<PyAny>,
    #[pyo3(get, set)]
    handles: Py<PyAny>,
    #[pyo3(get, set)]
    wakes_used: i64,
    #[pyo3(get, set)]
    shutting_down: bool,
}

impl PyBackgroundPool {
    fn session_tasks(&self, py: Python<'_>, session_id: &str) -> PyResult<Vec<Py<PyAny>>> {
        let mut out = Vec::new();
        for item in self.tasks.bind(py).try_iter()? {
            let task = item?;
            let owner: String = task.getattr("session_id")?.extract()?;
            if owner == session_id {
                out.push(task.unbind());
            }
        }
        Ok(out)
    }

    fn task_by_id(&self, py: Python<'_>, task_id: &str) -> PyResult<Option<Py<PyAny>>> {
        for item in self.tasks.bind(py).try_iter()? {
            let task = item?;
            let id: String = task.getattr("id")?.extract()?;
            if id == task_id {
                return Ok(Some(task.unbind()));
            }
        }
        Ok(None)
    }

    fn handle_by_id(&self, py: Python<'_>, task_id: &str) -> PyResult<Option<Py<PyAny>>> {
        let found = self
            .handles
            .bind(py)
            .call_method1("get", (task_id, py.None()))?;
        Ok(if found.is_none() {
            None
        } else {
            Some(found.unbind())
        })
    }

    /// Kill a handle on the caller's own loop, then say so on the record.
    async fn kill(shared: &Shared, handle: &Py<PyAny>) -> PyResult<()> {
        let awaitable = Python::attach(|py| {
            handle
                .bind(py)
                .call_method0("kill_group")
                .map(Bound::unbind)
        })?;
        await_py(shared, awaitable).await?;
        Ok(())
    }
}

#[pymethods]
impl PyBackgroundPool {
    #[new]
    #[pyo3(signature = (
        runner,
        rc,
        tasks = None,
        handles = None,
        wakes_used = 0,
        shutting_down = false,
    ))]
    fn new(
        py: Python<'_>,
        runner: Py<PyAny>,
        rc: Py<PyAny>,
        tasks: Option<Py<PyAny>>,
        handles: Option<Py<PyAny>>,
        wakes_used: i64,
        shutting_down: bool,
    ) -> Self {
        Self {
            runner,
            rc,
            tasks: tasks.unwrap_or_else(|| PyList::empty(py).into_any().unbind()),
            handles: handles.unwrap_or_else(|| PyDict::new(py).into_any().unbind()),
            wakes_used,
            shutting_down,
        }
    }

    /// The tasks belonging to one session.
    #[pyo3(name = "list")]
    fn list_py(&self, py: Python<'_>, session_id: &str) -> PyResult<Py<PyList>> {
        Ok(PyList::new(py, self.session_tasks(py, session_id)?)?.unbind())
    }

    fn get(&self, py: Python<'_>, task_id: &str) -> PyResult<Py<PyAny>> {
        Ok(self.task_by_id(py, task_id)?.unwrap_or_else(|| py.None()))
    }

    /// Start a command in the background.
    ///
    /// Every refusal happens before the process is spawned: a switched-off
    /// feature, a full pool. A run that got as far as a subprocess and then
    /// refused would leave the process behind.
    #[pyo3(signature = (
        *,
        command,
        session_id,
        tenant_id,
        notify_on_finish = false,
        expected_seconds = None,
        timeout_seconds = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn start(
        &self,
        py: Python<'_>,
        command: String,
        session_id: String,
        tenant_id: String,
        notify_on_finish: bool,
        expected_seconds: Option<Py<PyAny>>,
        timeout_seconds: Option<i64>,
    ) -> PyResult<Py<PyAny>> {
        let rc = snapshot_from_py(self.rc.bind(py))?;
        refuse_notify_when_disabled_py(rc.background_tasks_enabled, notify_on_finish)?;
        if !rc.background_tasks_enabled {
            return Err(PyValueError::new_err(ERROR_BACKGROUND_DISABLED));
        }
        let statuses: Vec<String> = self
            .session_tasks(py, &session_id)?
            .iter()
            .map(|task| task.bind(py).getattr("status")?.extract())
            .collect::<PyResult<_>>()?;
        if background::pool_is_full(&statuses, &rc) {
            return Err(PyValueError::new_err(ERROR_POOL_FULL));
        }
        let expected = expected_seconds.unwrap_or_else(|| py.None());
        let hard = background::compute_hard_timeout_seconds(
            timeout_seconds,
            optional_int(&expected, py),
            &rc,
        );

        let runner = self.runner.clone_ref(py);
        let tasks = self.tasks.clone_ref(py);
        let handles = self.handles.clone_ref(py);
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let awaitable = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let kwargs = PyDict::new(py);
                kwargs.set_item("timeout_seconds", hard)?;
                kwargs.set_item("session_id", &session_id)?;
                kwargs.set_item("tenant_id", &tenant_id)?;
                Ok(runner
                    .bind(py)
                    .call_method("spawn", (command.as_str(),), Some(&kwargs))?
                    .unbind())
            })?;
            let handle = await_py(&driven_shared, awaitable).await?;
            Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bound = handle.bind(py);
                let task = Py::new(
                    py,
                    PyBackgroundTask {
                        id: new_task_id_py(),
                        session_id,
                        tenant_id,
                        command,
                        status: STATUS_RUNNING.to_string(),
                        notify_on_finish,
                        expected_seconds: expected,
                        timeout_seconds: hard,
                        output: String::new(),
                        worker_id: bound.getattr("worker_id")?.extract()?,
                        pid: bound.getattr("pid")?.unbind(),
                        start_token: bound.getattr("start_token")?.extract()?,
                        adopted: false,
                        reason: String::new(),
                    },
                )?;
                tasks
                    .bind(py)
                    .call_method1("append", (task.clone_ref(py),))?;
                handles
                    .bind(py)
                    .set_item(task.borrow(py).id.as_str(), handle)?;
                Ok(task.into_any())
            })
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Take over a foreground command that outlived its window.
    ///
    /// It keeps the ceiling rather than the window it was started with, and it
    /// never asks for a wake: the caller is already in the turn that adopted
    /// it and is about to be told so.
    #[pyo3(signature = (
        *,
        command,
        session_id,
        tenant_id,
        output_so_far,
        handle,
        expected_seconds = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn adopt(
        &self,
        py: Python<'_>,
        command: String,
        session_id: String,
        tenant_id: String,
        output_so_far: &str,
        handle: Py<PyAny>,
        expected_seconds: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let rc = snapshot_from_py(self.rc.bind(py))?;
        let statuses: Vec<String> = self
            .session_tasks(py, &session_id)?
            .iter()
            .map(|task| task.bind(py).getattr("status")?.extract())
            .collect::<PyResult<_>>()?;
        if background::pool_is_full(&statuses, &rc) {
            return Err(PyValueError::new_err(ERROR_POOL_FULL));
        }
        let bound = handle.bind(py);
        let task = Py::new(
            py,
            PyBackgroundTask {
                id: new_task_id_py(),
                session_id,
                tenant_id,
                command,
                status: STATUS_RUNNING.to_string(),
                notify_on_finish: false,
                expected_seconds: expected_seconds.unwrap_or_else(|| py.None()),
                timeout_seconds: rc.background_max_timeout_seconds,
                output: background::clip_output(output_so_far, &rc),
                worker_id: bound.getattr("worker_id")?.extract()?,
                pid: bound.getattr("pid")?.unbind(),
                start_token: bound.getattr("start_token")?.extract()?,
                adopted: true,
                reason: String::new(),
            },
        )?;
        self.tasks
            .bind(py)
            .call_method1("append", (task.clone_ref(py),))?;
        self.handles
            .bind(py)
            .set_item(task.borrow(py).id.as_str(), handle)?;
        Settled::value(py, task.into_any()).map(|settled| settled.into_any())
    }

    /// Read the handle's current status and output onto the record.
    fn refresh(&self, py: Python<'_>, task_id: &str) -> PyResult<Py<PyAny>> {
        let task = self.task_by_id(py, task_id)?;
        let handle = self.handle_by_id(py, task_id)?;
        let (Some(task), Some(handle)) = (task, handle) else {
            // Either the record is gone or its handle is; the reference hands
            // back whatever record it found and asks the runner nothing.
            let found = self.task_by_id(py, task_id)?.unwrap_or_else(|| py.None());
            return Settled::value(py, found).map(|settled| settled.into_any());
        };
        let rc = self.rc.clone_ref(py);
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let awaitable =
                Python::attach(|py| handle.bind(py).call_method0("snapshot").map(Bound::unbind))?;
            let snapshot = await_py(&driven_shared, awaitable).await?;
            Python::attach(|py| -> PyResult<Py<PyAny>> {
                let pair = snapshot.bind(py);
                let status = pair.get_item(0)?;
                let output: String = pair.get_item(1)?.extract()?;
                let rc = snapshot_from_py(rc.bind(py))?;
                let bound = task.bind(py);
                bound.setattr("status", status)?;
                bound.setattr("output", background::clip_output(&output, &rc))?;
                Ok(task)
            })
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Kill the process group and say on the record that it was stopped.
    fn stop(&self, py: Python<'_>, task_id: &str) -> PyResult<Py<PyAny>> {
        let Some(task) = self.task_by_id(py, task_id)? else {
            return Settled::value(py, py.None()).map(|settled| settled.into_any());
        };
        let Some(handle) = self.handle_by_id(py, task_id)? else {
            return Settled::value(py, task).map(|settled| settled.into_any());
        };
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            Self::kill(&driven_shared, &handle).await?;
            Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bound = task.bind(py);
                bound.setattr("status", STATUS_STOPPED)?;
                bound.setattr("reason", REASON_STOPPED)?;
                Ok(task)
            })
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Kill a task's process group, but only once its identity is proven.
    ///
    /// A record whose handle has gone reads as orphaned. A record whose pid no
    /// longer belongs to it is left alone and says why: signalling a reused pid
    /// kills somebody else's work.
    fn reap(&self, py: Python<'_>, task_id: &str) -> PyResult<Py<PyAny>> {
        let Some(task) = self.task_by_id(py, task_id)? else {
            return Settled::value(py, py.None()).map(|settled| settled.into_any());
        };
        let Some(handle) = self.handle_by_id(py, task_id)? else {
            let bound = task.bind(py);
            bound.setattr("status", STATUS_ORPHANED)?;
            bound.setattr("reason", REASON_MISSING_HANDLE)?;
            return Settled::value(py, task).map(|settled| settled.into_any());
        };
        let safe = {
            let bound = task.bind(py);
            let live = handle.bind(py);
            background::reap_is_safe(
                bound.getattr("pid")?.extract().unwrap_or(None),
                &bound.getattr("start_token")?.extract::<String>()?,
                live.getattr("pid")?.extract().unwrap_or(None),
                &live.getattr("start_token")?.extract::<String>()?,
            )
        };
        if !safe {
            task.bind(py)
                .setattr("reason", REASON_REAP_IDENTITY_MISMATCH)?;
            return Settled::value(py, task).map(|settled| settled.into_any());
        }
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            Self::kill(&driven_shared, &handle).await?;
            Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bound = task.bind(py);
                bound.setattr("status", STATUS_STOPPED)?;
                bound.setattr("reason", REASON_REAPED)?;
                Ok(task)
            })
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    fn worker_died(&mut self, py: Python<'_>, worker_id: &str) -> PyResult<()> {
        let rebuilt = mark_orphaned_on_worker_death_py(py, self.tasks.bind(py).clone(), worker_id)?;
        self.tasks = rebuilt.into_any();
        Ok(())
    }

    /// The finished tasks that asked to be woken for, spending one wake.
    ///
    /// The flag is cleared on the tasks that were named, so the same finish
    /// cannot be woken for twice.
    fn drain_wakes(&mut self, py: Python<'_>, session_id: &str) -> PyResult<Py<PyList>> {
        let mut finished: Vec<Py<PyAny>> = Vec::new();
        for task in self.session_tasks(py, session_id)? {
            let bound = task.bind(py);
            let status: String = bound.getattr("status")?.extract()?;
            if background::is_terminal(&status) && bound.getattr("notify_on_finish")?.is_truthy()? {
                finished.push(task);
            }
        }
        let rows: Vec<(String, bool)> = finished
            .iter()
            .map(|task| -> PyResult<(String, bool)> {
                let bound = task.bind(py);
                Ok((
                    bound.getattr("id")?.extract()?,
                    bound.getattr("notify_on_finish")?.is_truthy()?,
                ))
            })
            .collect::<PyResult<_>>()?;
        let rc = snapshot_from_py(self.rc.bind(py))?;
        let ids = background::collect_wake(&rows, self.shutting_down, self.wakes_used, &rc);
        if !ids.is_empty() {
            self.wakes_used += 1;
            for task in &finished {
                let bound = task.bind(py);
                let id: String = bound.getattr("id")?.extract()?;
                if ids.contains(&id) {
                    bound.setattr("notify_on_finish", false)?;
                }
            }
        }
        Ok(PyList::new(py, ids)?.unbind())
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "BackgroundPool(runner={}, rc={}, tasks={}, handles={}, wakes_used={}, shutting_down={})",
            self.runner.bind(py).repr()?,
            self.rc.bind(py).repr()?,
            self.tasks.bind(py).repr()?,
            self.handles.bind(py).repr()?,
            self.wakes_used,
            if self.shutting_down { "True" } else { "False" },
        ))
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "background", "protocore._native.runtime.background")?;
    m.add(
        "TERMINAL_STATUSES",
        PyFrozenSet::new(m.py(), TERMINAL_STATUSES)?,
    )?;
    m.add("ADOPT_CONTINUE", ADOPT_CONTINUE)?;
    m.add("ADOPT_ADOPT", ADOPT_ADOPT)?;
    m.add("ADOPT_KILL_CANCEL", ADOPT_KILL_CANCEL)?;
    m.add("ADOPT_KILL_POOL_FULL", ADOPT_KILL_POOL_FULL)?;
    m.add("ADOPT_KILL_DISABLED", ADOPT_KILL_DISABLED)?;
    m.add_class::<PyBackgroundTask>()?;
    m.add_class::<PyFakeHandle>()?;
    m.add_class::<PyFakeRunner>()?;
    m.add_class::<PyBackgroundPool>()?;
    m.add_function(wrap_pyfunction!(new_task_id_py, &m)?)?;
    m.add_function(wrap_pyfunction!(compute_hard_timeout_seconds_py, &m)?)?;
    m.add_function(wrap_pyfunction!(refuse_notify_when_disabled_py, &m)?)?;
    m.add_function(wrap_pyfunction!(running_count_py, &m)?)?;
    m.add_function(wrap_pyfunction!(pool_is_full_py, &m)?)?;
    m.add_function(wrap_pyfunction!(decide_foreground_py, &m)?)?;
    m.add_function(wrap_pyfunction!(adopt_notice_py, &m)?)?;
    m.add_function(wrap_pyfunction!(mark_orphaned_on_worker_death_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reap_is_safe_py, &m)?)?;
    m.add_function(wrap_pyfunction!(collect_wake_py, &m)?)?;
    m.add_function(wrap_pyfunction!(clip_output_py, &m)?)?;
    Ok(())
}
