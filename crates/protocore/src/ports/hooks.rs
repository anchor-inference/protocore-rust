// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hooks: `IHookManager` (`contracts/hooks.py`) and the lifecycle registry
//! `ILifecycleRegistry` with its handler types (`contracts/middleware.py`).

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use super::contract::{
    HookEvent, HookResult, HookSpec, LifecycleContext, LifecycleFailure, LifecycleOutcome,
    LifecycleRegistration, LifecycleScope, RegistrationKind,
};
use super::drive::CallCx;
use super::{HostValue, PortError, PortFuture};

/// `IHookManager` (`contracts/hooks.py:97`).
pub trait HookManager: Send + Sync {
    /// `async def invoke(event, payload, tenant_id) -> HookResult` (`:100`).
    fn invoke<'a>(
        &'a self,
        cx: &CallCx,
        event: HookEvent,
        payload: Map<String, Value>,
        tenant_id: &str,
    ) -> PortFuture<'a, HookResult>;
    /// `async def register(spec)` (`:118`).
    fn register<'a>(&'a self, cx: &CallCx, spec: HookSpec) -> PortFuture<'a, ()>;
    /// `async def unregister(hook_id, tenant_id)` (`:122`).
    fn unregister<'a>(&'a self, cx: &CallCx, hook_id: &str, tenant_id: &str) -> PortFuture<'a, ()>;
    /// `async def list(tenant_id, *, event=None)` (`:126`).
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        event: Option<HookEvent>,
    ) -> PortFuture<'a, Vec<HookSpec>>;
}

/// `AroundNext = Callable[[LifecycleContext], Awaitable[Any]]`
/// (`contracts/middleware.py:191`): the rest of an `around` chain. It may be
/// called more than once — the reference does not forbid it
/// (`hooks/manager.py:268-283`) — so it is `Fn`, and each call is a new run
/// of the rest of the chain.
pub type AroundNext = Arc<
    dyn Fn(LifecycleContext) -> BoxFuture<'static, Result<Value, LifecycleFailure>> + Send + Sync,
>;

/// `LifecycleHandler = Callable[[LifecycleContext], Any]` (`:188`): sync or
/// async; the value is read according to the registration's kind.
pub type LifecycleHandler =
    Arc<dyn Fn(LifecycleContext) -> BoxFuture<'static, Result<HostValue, PortError>> + Send + Sync>;

/// `AroundHandler = Callable[[LifecycleContext, AroundNext], Any]` (`:192`).
pub type AroundHandler = Arc<
    dyn Fn(LifecycleContext, AroundNext) -> BoxFuture<'static, Result<HostValue, PortError>>
        + Send
        + Sync,
>;

/// What `ILifecycleRegistry.register` takes as its handler.
#[derive(Clone)]
#[non_exhaustive]
pub enum Handler {
    /// A decide, transform or observe handler.
    Lifecycle(LifecycleHandler),
    /// A handler that runs around the action.
    Around(AroundHandler),
}

/// The keyword arguments of `ILifecycleRegistry.register`: the pin leaves
/// their defaults to the implementation (`= ...`), so `None` means "not
/// passed".
#[derive(Clone, Debug, Default)]
pub struct RegisterArgs {
    /// Who registers; a disposer removes by owner.
    pub owner: String,
    /// Where it applies; `None` leaves it to the registry.
    pub scope: Option<LifecycleScope>,
    /// The order among registrations; `None` leaves it to the registry.
    pub priority: Option<i64>,
    /// The handler's timeout in seconds (`Some(None)` is no limit); `None` leaves it to the
    /// registry.
    pub timeout_s: Option<Option<f64>>,
}

/// `LifecycleDisposer` (`contracts/middleware.py:195`): calling it removes the
/// registration once.
pub trait Disposer: Send + Sync {
    /// `disposer()` — `True` when this call removed the registration.
    fn dispose(&self) -> bool;
    /// `disposer.disposed`.
    fn disposed(&self) -> bool;
    /// The owner of the registration.
    fn owner(&self) -> &str;
    /// Its coordinate.
    fn point(&self) -> &HookEvent;
}

/// `ILifecycleRegistry` (`contracts/middleware.py:254`).
pub trait LifecycleRegistry: Send + Sync {
    /// `register(point, kind, handler, *, owner, scope=..., priority=...,
    /// timeout_s=...) -> LifecycleDisposer` (`:257`) — sync.
    fn register(
        &self,
        cx: &CallCx,
        point: HookEvent,
        kind: RegistrationKind,
        handler: Handler,
        args: RegisterArgs,
    ) -> Result<Arc<dyn Disposer>, PortError>;
    /// `registrations(point=...)` (`:271`) — sync.
    fn registrations(
        &self,
        cx: &CallCx,
        point: Option<&HookEvent>,
    ) -> Result<Vec<LifecycleRegistration>, PortError>;
    /// `async def dispatch(context) -> LifecycleOutcome` (`:277`).
    fn dispatch<'a>(
        &'a self,
        cx: &CallCx,
        context: LifecycleContext,
    ) -> PortFuture<'a, LifecycleOutcome>;
    /// `async def around(context, next_) -> LifecycleOutcome` (`:281`).
    fn around<'a>(
        &'a self,
        cx: &CallCx,
        context: LifecycleContext,
        next: AroundNext,
    ) -> PortFuture<'a, LifecycleOutcome>;
}
