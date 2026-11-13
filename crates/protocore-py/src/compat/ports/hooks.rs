// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hooks of the host: `IHookManager`, `ILifecycleRegistry`.

use std::sync::Arc;

use protocore::ports::contract::{
    HookEvent, HookResult, HookSpec, LifecycleContext, LifecycleOutcome, LifecycleRegistration,
    RegistrationKind,
};
use protocore::ports::drive::CallCx;
use protocore::ports::hooks::{
    AroundNext, Disposer, Handler, HookManager, LifecycleRegistry, RegisterArgs,
};
use protocore::ports::{PortError, PortFuture};
use pyo3::prelude::*;
use serde_json::{Map, Value};

use crate::compat::convert::{Args, ToHost, waits_for_types};
use crate::compat::host::{HostObj, Shape, shape};
use crate::rt::host_error::port_error_from_py;

const HM_INVOKE: Shape = shape!(
    "protocore.contracts.hooks.IHookManager",
    "invoke",
    Async,
    ["event", "payload", "tenant_id"],
    []
);
const HM_REGISTER: Shape = shape!(
    "protocore.contracts.hooks.IHookManager",
    "register",
    Async,
    ["spec"],
    []
);
const HM_UNREGISTER: Shape = shape!(
    "protocore.contracts.hooks.IHookManager",
    "unregister",
    Async,
    ["hook_id", "tenant_id"],
    []
);
const HM_LIST: Shape = shape!(
    "protocore.contracts.hooks.IHookManager",
    "list",
    Async,
    ["tenant_id"],
    ["event"]
);
const LR_REGISTRATIONS: Shape = shape!(
    "protocore.contracts.middleware.ILifecycleRegistry",
    "registrations",
    Sync,
    [],
    ["point"]
);
const LR_DISPATCH: Shape = shape!(
    "protocore.contracts.middleware.ILifecycleRegistry",
    "dispatch",
    Async,
    ["context"],
    []
);

const LR_AROUND: Shape = shape!(
    "protocore.contracts.middleware.ILifecycleRegistry",
    "around",
    Async,
    ["context", "next_"],
    []
);

/// The `next_` the host's `around` is handed: the rest of the chain as a
/// callable returning a native coroutine.
struct NextCallable(AroundNext);

impl ToHost for NextCallable {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::bind::hooks::around_next_to_host(py, self.0)
    }
}

/// `IHookManager` of the host.
pub(crate) struct PyHookManager(pub(crate) HostObj);

impl HookManager for PyHookManager {
    fn invoke<'a>(
        &'a self,
        cx: &CallCx,
        event: HookEvent,
        payload: Map<String, Value>,
        tenant_id: &str,
    ) -> PortFuture<'a, HookResult> {
        self.0.call_async(
            cx,
            &HM_INVOKE,
            Args::new()
                .pos(event)
                .pos(payload)
                .pos(tenant_id.to_owned()),
        )
    }
    fn register<'a>(&'a self, cx: &CallCx, spec: HookSpec) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &HM_REGISTER, Args::new().pos(spec))
    }
    fn unregister<'a>(&'a self, cx: &CallCx, hook_id: &str, tenant_id: &str) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &HM_UNREGISTER,
            Args::new()
                .pos(hook_id.to_owned())
                .pos(tenant_id.to_owned()),
        )
    }
    fn list<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        event: Option<HookEvent>,
    ) -> PortFuture<'a, Vec<HookSpec>> {
        self.0.call_async(
            cx,
            &HM_LIST,
            Args::new().pos(tenant_id.to_owned()).kw_opt("event", event),
        )
    }
}

/// `ILifecycleRegistry` of the host. `register` and `around` hand the host
/// a native handler or continuation as a Python callable returning an
/// awaitable, and `registrations` reads `LifecycleRegistration` back: both
/// wait for those types to be Python objects.
pub(crate) struct PyLifecycleRegistry(pub(crate) HostObj);

fn waits<T>(what: &str) -> Result<T, PortError> {
    Err(
        crate::rt::gil::py_try_enter(|py| port_error_from_py(py, waits_for_types(what)))
            .unwrap_or_else(|e| e.into_port()),
    )
}

impl LifecycleRegistry for PyLifecycleRegistry {
    fn register(
        &self,
        _cx: &CallCx,
        _point: HookEvent,
        _kind: RegistrationKind,
        _handler: Handler,
        _args: RegisterArgs,
    ) -> Result<Arc<dyn Disposer>, PortError> {
        waits(
            "protocore.contracts.middleware.LifecycleHandler (a native handler as a Python callable)",
        )
    }
    fn registrations(
        &self,
        cx: &CallCx,
        point: Option<&HookEvent>,
    ) -> Result<Vec<LifecycleRegistration>, PortError> {
        self.0.call_sync(
            cx,
            &LR_REGISTRATIONS,
            Args::new().kw_opt("point", point.copied()),
        )
    }
    fn dispatch<'a>(
        &'a self,
        cx: &CallCx,
        context: LifecycleContext,
    ) -> PortFuture<'a, LifecycleOutcome> {
        self.0
            .call_async(cx, &LR_DISPATCH, Args::new().pos(context))
    }
    fn around<'a>(
        &'a self,
        cx: &CallCx,
        context: LifecycleContext,
        next: AroundNext,
    ) -> PortFuture<'a, LifecycleOutcome> {
        self.0.call_async(
            cx,
            &LR_AROUND,
            Args::new().pos(context).pos(NextCallable(next)),
        )
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    HM_INVOKE,
    HM_REGISTER,
    HM_UNREGISTER,
    HM_LIST,
    LR_REGISTRATIONS,
    LR_DISPATCH,
    LR_AROUND,
];
