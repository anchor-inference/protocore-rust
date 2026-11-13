// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Background work: `IBackgroundTaskPool`, `IWorkPool`, `WorkHandle`
//! (`contracts/background.py`). The task view (`BackgroundTaskView`) and the
//! records are the contracts' own.

use std::sync::Arc;

use futures::future::BoxFuture;

use super::contract::{TaskRecord, TaskView, WorkSpec};
use super::drive::CallCx;
use super::{HostValue, PortError, PortFuture};

/// `IBackgroundTaskPool` (`contracts/background.py:261`).
pub trait BackgroundTaskPool: Send + Sync {
    /// `mark_session_attached(session_id)` (`:264`) — sync.
    fn mark_session_attached(&self, cx: &CallCx, session_id: &str) -> Result<(), PortError>;
    /// `async def ensure_session_attached(session_id) -> bool` (`:276`).
    fn ensure_session_attached<'a>(&'a self, cx: &CallCx, session_id: &str)
    -> PortFuture<'a, bool>;
    /// `list(session_id) -> Sequence[BackgroundTaskView]` (`:300`) — sync.
    fn list(&self, cx: &CallCx, session_id: &str) -> Result<Vec<TaskView>, PortError>;
    /// `get(task_id) -> BackgroundTaskView | None` (`:303`) — sync.
    fn get(&self, cx: &CallCx, task_id: &str) -> Result<Option<TaskView>, PortError>;
    /// `async def refresh(task_id) -> object` (`:306`).
    fn refresh<'a>(&'a self, cx: &CallCx, task_id: &str) -> PortFuture<'a, HostValue>;
    /// `drain_wakes(session_id) -> Sequence[str]` (`:309`) — sync.
    fn drain_wakes(&self, cx: &CallCx, session_id: &str) -> Result<Vec<String>, PortError>;
    /// `stopper = getattr(pool, "stop_session", None)` and, when the pool
    /// has one, `await stopper(scope, grace_seconds)`, as a run retiring
    /// its own background work asks (`runtime/query_engine.py:2179-2183`).
    /// The value `stop_session` returns is not read. `false`: the pool has
    /// no `stop_session` (a pool that is not an `IWorkPool`), and nothing
    /// was called.
    fn stop_session_if_any<'a>(
        &'a self,
        cx: &CallCx,
        scope: &str,
        grace_seconds: f64,
    ) -> PortFuture<'a, bool> {
        let _ = (cx, scope, grace_seconds);
        super::ready(Ok(false))
    }
}

/// `TerminalObserver = Callable[[TaskRecord], None]` (`contracts/background.py:229`): called with the record of
/// a task that reached a terminal state.
pub type TerminalObserver = Arc<dyn Fn(TaskRecord) + Send + Sync>;

/// `StartWork = Callable[[str], Awaitable[WorkHandle[object]]]`
/// (`contracts/background.py:226`): starts the work under the task id it is
/// given.
pub type StartWork =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Arc<dyn WorkHandle>, PortError>> + Send + Sync>;

/// What `IWorkPool.subscribe` returns: calling it unsubscribes.
pub type Unsubscribe = Box<dyn FnOnce() + Send>;

/// `IWorkPool` (`contracts/background.py:314`).
pub trait WorkPool: Send + Sync {
    /// `async def launch(spec, start) -> TaskRecord` (`:324`).
    fn launch<'a>(
        &'a self,
        cx: &CallCx,
        spec: WorkSpec,
        start: StartWork,
    ) -> PortFuture<'a, TaskRecord>;
    /// `handle(task_id) -> WorkHandle | None` (`:334`) — sync.
    fn handle(&self, cx: &CallCx, task_id: &str) -> Result<Option<Arc<dyn WorkHandle>>, PortError>;
    /// `async def stop(task_id, grace_seconds=0.0) -> TaskRecord | None`
    /// (`:337`).
    fn stop<'a>(
        &'a self,
        cx: &CallCx,
        task_id: &str,
        grace_seconds: f64,
    ) -> PortFuture<'a, Option<TaskRecord>>;
    /// `async def stop_session(scope, grace_seconds=0.0)` (`:340`).
    fn stop_session<'a>(
        &'a self,
        cx: &CallCx,
        scope: &str,
        grace_seconds: f64,
    ) -> PortFuture<'a, Vec<TaskRecord>>;
    /// `subscribe(on_terminal) -> Callable[[], None]` (`:358`) — sync.
    fn subscribe(
        &self,
        cx: &CallCx,
        on_terminal: TerminalObserver,
    ) -> Result<Unsubscribe, PortError>;
}

/// `WorkHandle[WorkResultT]` (`contracts/background.py:203`); the result is
/// the host's value.
pub trait WorkHandle: Send + Sync {
    /// `identity() -> TaskRecord` (`:213`) — sync.
    fn identity(&self, cx: &CallCx) -> Result<TaskRecord, PortError>;
    /// `async def wait() -> WorkResultT` (`:216`).
    fn wait<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, HostValue>;
    /// `async def stop(grace_seconds=0.0) -> TaskRecord` (`:219`).
    fn stop<'a>(&'a self, cx: &CallCx, grace_seconds: f64) -> PortFuture<'a, TaskRecord>;
}
