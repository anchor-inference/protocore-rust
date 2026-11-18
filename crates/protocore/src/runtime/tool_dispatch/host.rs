// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A `ToolDispatcher` the host put on the engine.
//!
//! `_ensure_tool_dispatcher(engine)` (`runtime/query.py:13564`) reuses the
//! object it finds at `engine._tool_dispatcher` when it is a
//! `ToolDispatcher`, a subclass included, and the serial dispatch, the
//! deferred drain of a batch and the consecutive-error cap of the replay go
//! through it. The host's object is a port here: the turn hands it the call
//! with the arguments the reference passes to `dispatch`, and takes back
//! the events it yielded and the outcome that ended them. The roles and the
//! classifier the cap reads are the host object's own (`self._roles`,
//! `self._resilience_classifier`, `runtime/tool_dispatch.py:1146-1152`).

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::contracts::tool_registry::ToolVisibilityPolicy;
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::tools::ToolContext;
use crate::contracts::types::ToolCall;
use crate::ports::PortFuture;
use crate::ports::drive::CallCx;
use crate::ports::drive::{DriveId, DriveScope};
use crate::ports::policy::ResilienceClassifier;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::query_engine::TurnError;

use super::DispatchOutcome;

/// `on_dispatch_start(tool_call)`: the step the dispatcher awaits past every
/// gate, just before the tool runs. The host's dispatcher awaits it from its
/// own code, so the step runs on a drive of its own: the drive's scope and
/// id it is given.
pub type HostDispatchStart = Box<
    dyn FnOnce(Arc<dyn DriveScope>, DriveId) -> BoxFuture<'static, Result<(), TurnError>>
        + Send
        + Sync,
>;

/// The keyword arguments of one `dispatcher.dispatch(...)`
/// (`query.py:6971-6998` for the deferred drain, `:12139-12190` for the
/// serial dispatch).
#[non_exhaustive]
pub struct HostDispatchCall {
    /// The call.
    pub tool_call: ToolCall,
    /// Its context.
    pub ctx: ToolContext,
    /// Which tools the run may see.
    pub visibility_policy: ToolVisibilityPolicy,
    /// The tool's timeout, in seconds.
    pub timeout_seconds: i64,
    /// The only tools a subagent may use, for a child run.
    pub subagent_whitelist: Option<Vec<String>>,
    /// Whether the call is made by a child run.
    pub child_run: bool,
    /// The call a person already approved, when this is it.
    pub preapproved_tool_call_id: Option<String>,
    /// What runs when the dispatch starts, when the caller gives it.
    pub on_dispatch_start: Option<HostDispatchStart>,
    /// `admit_evidence=lambda records, producer:
    /// engine.append_tool_evidence(records, producer=producer)`: both
    /// callers pass it.
    pub admit_evidence: bool,
    /// `lifecycle=_lifecycle_registry(engine)`: whether the engine's
    /// registry is live (there and `typed_hooks_enabled`).
    pub lifecycle: bool,
}

/// What `async for item in dispatcher.dispatch(...)` collected: the events
/// in the order they came and the `DispatchOutcome` that stopped the loop,
/// `None` when the generator ended without one.
pub struct HostDispatched {
    /// The events, in the order they came.
    pub events: Vec<TurnEvent>,
    /// The outcome, once one came.
    pub outcome: Option<DispatchOutcome>,
}

/// `engine._tool_dispatcher`, a `ToolDispatcher` of the host.
pub trait HostToolDispatcher: Send + Sync {
    /// `async for item in self.dispatch(**call)`, up to the outcome.
    fn dispatch<'a>(
        &'a self,
        cx: &CallCx,
        call: HostDispatchCall,
    ) -> PortFuture<'a, HostDispatched>;
    /// `self._roles`, as the last [`settle`](Self::settle) read it.
    fn roles(&self) -> Arc<ToolRoleMap>;
    /// `self._resilience_classifier`, as the last [`settle`](Self::settle)
    /// read it.
    fn classifier(&self) -> Option<Arc<dyn ResilienceClassifier>>;
    /// Called before each application of the consecutive-error cap with
    /// this dispatcher (`_ensure_tool_dispatcher(engine)._apply_consecutive_error_cap`,
    /// `query.py:10674`), which the reference looks up on the object every
    /// time: what the object answers now for its roles and classifier is
    /// what [`roles`](Self::roles) and [`classifier`](Self::classifier)
    /// answer next. An error refuses the application (a method the crate
    /// would skip is defined on the object now). The default answers what
    /// it has.
    fn settle(&self, cx: &CallCx) -> Result<(), crate::ports::PortError> {
        let _ = cx;
        Ok(())
    }
}
