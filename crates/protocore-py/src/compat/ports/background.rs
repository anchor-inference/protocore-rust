// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The background pool of the host: `IBackgroundTaskPool`, `IWorkPool`,
//! `WorkHandle`, and the task views it hands out.

use std::sync::Arc;

use protocore::contracts::background::{AgentRef, BackgroundTaskView};
use protocore::ports::background::{
    BackgroundTaskPool, StartWork, TerminalObserver, Unsubscribe, WorkHandle, WorkPool,
};
use protocore::ports::contract::{TaskRecord, TaskView, WorkSpec};
use protocore::ports::drive::CallCx;
use protocore::ports::{HostValue, PortError, PortFuture, ready};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyTuple};

use crate::compat::convert::{Args, FromHost, enum_value, waits_for_types};
use crate::compat::host::{HostObj, Shape, shape};
use crate::rt::gil::py_try_enter;
use crate::rt::host_error::port_error_from_py;

const BP_MARK: Shape = shape!(
    "protocore.contracts.background.IBackgroundTaskPool",
    "mark_session_attached",
    Sync,
    ["session_id"],
    []
);
const BP_ENSURE: Shape = shape!(
    "protocore.contracts.background.IBackgroundTaskPool",
    "ensure_session_attached",
    Async,
    ["session_id"],
    []
);
const BP_LIST: Shape = shape!(
    "protocore.contracts.background.IBackgroundTaskPool",
    "list",
    Sync,
    ["session_id"],
    []
);
const BP_GET: Shape = shape!(
    "protocore.contracts.background.IBackgroundTaskPool",
    "get",
    Sync,
    ["task_id"],
    []
);
const BP_REFRESH: Shape = shape!(
    "protocore.contracts.background.IBackgroundTaskPool",
    "refresh",
    Async,
    ["task_id"],
    []
);
const BP_DRAIN: Shape = shape!(
    "protocore.contracts.background.IBackgroundTaskPool",
    "drain_wakes",
    Sync,
    ["session_id"],
    []
);
const WP_HANDLE: Shape = shape!(
    "protocore.contracts.background.IWorkPool",
    "handle",
    Sync,
    ["task_id"],
    []
);
const WP_STOP: Shape = shape!(
    "protocore.contracts.background.IWorkPool",
    "stop",
    Async,
    ["task_id", "grace_seconds"],
    []
);
const WP_STOP_SESSION: Shape = shape!(
    "protocore.contracts.background.IWorkPool",
    "stop_session",
    Async,
    ["scope", "grace_seconds"],
    []
);
const WP_SUBSCRIBE: Shape = shape!(
    "protocore.contracts.background.IWorkPool",
    "subscribe",
    Sync,
    ["on_terminal"],
    []
);
const WH_IDENTITY: Shape = shape!(
    "protocore.contracts.background.WorkHandle",
    "identity",
    Sync,
    [],
    []
);
const WH_WAIT: Shape = shape!(
    "protocore.contracts.background.WorkHandle",
    "wait",
    Async,
    [],
    []
);
const WH_STOP: Shape = shape!(
    "protocore.contracts.background.WorkHandle",
    "stop",
    Async,
    ["grace_seconds"],
    []
);

/// A task view of the host, read once into a snapshot: the view is
/// read-only, and the reference reads its fields right after `list`/`get`.
#[derive(Debug)]
pub(crate) struct TaskSnapshot {
    id: String,
    status: String,
    kind: String,
    label: String,
    exit_code: Option<i64>,
    error: String,
    duration_seconds: Option<f64>,
    agent: Option<AgentRef>,
}

impl BackgroundTaskView for TaskSnapshot {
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

impl FromHost for TaskView {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let text = |name: &str| -> PyResult<String> {
            let v = value.getattr(name)?;
            if v.is_none() {
                Ok(String::new())
            } else {
                enum_value(&v)
            }
        };
        let agent = value.getattr("agent")?;
        Ok(Arc::new(TaskSnapshot {
            id: value.getattr("id")?.extract()?,
            status: text("status")?,
            kind: text("kind")?,
            label: text("label")?,
            exit_code: value.getattr("exit_code")?.extract()?,
            error: text("error")?,
            duration_seconds: value.getattr("duration_seconds")?.extract()?,
            agent: Option::<AgentRef>::from_host(&agent)?,
        }))
    }
}

/// `IBackgroundTaskPool` (and `IWorkPool`) of the host.
pub(crate) struct PyWorkPool(pub(crate) HostObj);

impl BackgroundTaskPool for PyWorkPool {
    fn mark_session_attached(&self, cx: &CallCx, session_id: &str) -> Result<(), PortError> {
        self.0
            .call_sync(cx, &BP_MARK, Args::new().pos(session_id.to_owned()))
    }
    fn ensure_session_attached<'a>(
        &'a self,
        cx: &CallCx,
        session_id: &str,
    ) -> PortFuture<'a, bool> {
        self.0
            .call_async(cx, &BP_ENSURE, Args::new().pos(session_id.to_owned()))
    }
    fn list(&self, cx: &CallCx, session_id: &str) -> Result<Vec<TaskView>, PortError> {
        self.0
            .call_sync(cx, &BP_LIST, Args::new().pos(session_id.to_owned()))
    }
    fn get(&self, cx: &CallCx, task_id: &str) -> Result<Option<TaskView>, PortError> {
        self.0
            .call_sync(cx, &BP_GET, Args::new().pos(task_id.to_owned()))
    }
    fn refresh<'a>(&'a self, cx: &CallCx, task_id: &str) -> PortFuture<'a, HostValue> {
        self.0
            .call_async(cx, &BP_REFRESH, Args::new().pos(task_id.to_owned()))
    }
    fn drain_wakes(&self, cx: &CallCx, session_id: &str) -> Result<Vec<String>, PortError> {
        self.0
            .call_sync(cx, &BP_DRAIN, Args::new().pos(session_id.to_owned()))
    }
    fn stop_session_if_any<'a>(
        &'a self,
        cx: &CallCx,
        scope: &str,
        grace_seconds: f64,
    ) -> PortFuture<'a, bool> {
        // `await stopper(scope, grace)`: positional, the value unread.
        self.0.call_async_if_present(
            cx,
            &WP_STOP_SESSION,
            Args::new().pos(scope.to_owned()).pos(grace_seconds),
        )
    }
}

fn waits<T>(what: &str) -> Result<T, PortError> {
    Err(
        py_try_enter(|py| port_error_from_py(py, waits_for_types(what)))
            .unwrap_or_else(|e| e.into_port()),
    )
}

impl WorkPool for PyWorkPool {
    fn launch<'a>(
        &'a self,
        _cx: &CallCx,
        _spec: WorkSpec,
        _start: StartWork,
    ) -> PortFuture<'a, TaskRecord> {
        // `start(task_id)` must reach the host as a Python callable whose
        // awaitable resolves to a `WorkHandle` the host can use; a native
        // handle has no Python class yet.
        ready(waits(
            "protocore.contracts.background.WorkHandle (a native handle as a Python object)",
        ))
    }
    fn handle(&self, cx: &CallCx, task_id: &str) -> Result<Option<Arc<dyn WorkHandle>>, PortError> {
        self.0
            .call_sync(cx, &WP_HANDLE, Args::new().pos(task_id.to_owned()))
    }
    fn stop<'a>(
        &'a self,
        cx: &CallCx,
        task_id: &str,
        grace_seconds: f64,
    ) -> PortFuture<'a, Option<TaskRecord>> {
        self.0.call_async(
            cx,
            &WP_STOP,
            Args::new().pos(task_id.to_owned()).pos(grace_seconds),
        )
    }
    fn stop_session<'a>(
        &'a self,
        cx: &CallCx,
        scope: &str,
        grace_seconds: f64,
    ) -> PortFuture<'a, Vec<TaskRecord>> {
        self.0.call_async(
            cx,
            &WP_STOP_SESSION,
            Args::new().pos(scope.to_owned()).pos(grace_seconds),
        )
    }
    fn subscribe(
        &self,
        cx: &CallCx,
        on_terminal: TerminalObserver,
    ) -> Result<Unsubscribe, PortError> {
        let unsubscribe: Unsubscriber =
            self.0
                .call_sync(cx, &WP_SUBSCRIBE, Args::new().pos(Observer(on_terminal)))?;
        Ok(Box::new(move || {
            let _ = py_try_enter(|py| {
                if let Err(err) = unsubscribe.0.bind(py).call0() {
                    err.write_unraisable(py, None);
                }
            });
        }))
    }
}

/// The crate's terminal observer as the Python callable the pool calls with
/// each terminal `TaskRecord`.
struct Observer(TerminalObserver);

impl crate::compat::convert::ToHost for Observer {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let observer = self.0;
        let f = PyCFunction::new_closure(
            py,
            None,
            None,
            move |args: &Bound<'_, PyTuple>, _kw| -> PyResult<()> {
                let record = TaskRecord::from_host(&args.get_item(0)?)?;
                let observer = observer.clone();
                // The observer is native code: let go of the GIL while it runs.
                args.py().detach(move || observer(record));
                Ok(())
            },
        )?;
        Ok(f.into_any().unbind())
    }
}

/// What `subscribe` returned: the callable that unsubscribes.
struct Unsubscriber(Py<PyAny>);

impl FromHost for Unsubscriber {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Unsubscriber(value.clone().unbind()))
    }
}

/// A `WorkHandle` of the host.
pub(crate) struct PyWorkHandle(pub(crate) HostObj);

impl WorkHandle for PyWorkHandle {
    fn identity(&self, cx: &CallCx) -> Result<TaskRecord, PortError> {
        self.0.call_sync(cx, &WH_IDENTITY, Args::new())
    }
    fn wait<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, HostValue> {
        self.0.call_async(cx, &WH_WAIT, Args::new())
    }
    fn stop<'a>(&'a self, cx: &CallCx, grace_seconds: f64) -> PortFuture<'a, TaskRecord> {
        self.0
            .call_async(cx, &WH_STOP, Args::new().pos(grace_seconds))
    }
}

impl FromHost for Arc<dyn WorkHandle> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Arc::new(PyWorkHandle(HostObj::new(value))))
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    BP_MARK,
    BP_ENSURE,
    BP_LIST,
    BP_GET,
    BP_REFRESH,
    BP_DRAIN,
    WP_HANDLE,
    WP_STOP,
    WP_STOP_SESSION,
    WP_SUBSCRIBE,
    WH_IDENTITY,
    WH_WAIT,
    WH_STOP,
];
