// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tools of the host and what decides about them.

use std::sync::Arc;

use protocore::ports::contract::{
    EvidenceProducerBinding, ToolContext, ToolDefinition, ToolDocument, ToolGroup,
    ToolInvocationRecord, ToolPermissionDecision, ToolResult, ToolVisibilityPolicy,
    TransportCallSpec,
};
use protocore::ports::drive::CallCx;
use protocore::ports::tools::{
    DelegationTool, GroupDeclaration, SurfaceArgs, Tool, ToolOutcomeStore, ToolRegistry,
    ToolRetriever, ToolSafetyPolicy, ToolSearchArgs, ToolTransport,
};
use protocore::ports::{HostValue, PortError, PortFuture};
use pyo3::prelude::*;
use serde_json::{Map, Value};

use crate::compat::convert::{Args, FromHost, PyHost, ToHost, waits_for_types};
use crate::compat::host::{HostObj, Shape, shape};

const TL_NAME: Shape = shape!("protocore.contracts.tools.Tool", "name", Attr, [], []);
const TL_DEFINITION: Shape = shape!("protocore.contracts.tools.Tool", "definition", Attr, [], []);
const TL_EVIDENCE: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "evidence_producer",
    Attr,
    [],
    []
);
const TL_UNTRUSTED: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "output_trust",
    Attr,
    [],
    []
);
const TL_ALWAYS_LOAD: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "always_load",
    Attr,
    [],
    []
);
const TL_TOOL_GROUP: Shape = shape!("protocore.contracts.tools.Tool", "tool_group", Attr, [], []);
const TL_TOOL_ROLES: Shape = shape!("protocore.contracts.tools.Tool", "tool_roles", Attr, [], []);
const TL_CONCURRENT_SAFE: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "is_concurrent_safe",
    Attr,
    [],
    []
);
const TL_DESTRUCTIVE: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "is_destructive",
    Attr,
    [],
    []
);
const TL_SHOULD_DEFER: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "should_defer",
    Attr,
    [],
    []
);
const TL_DEFAULT_TIMEOUT_MS: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "default_timeout_ms",
    Attr,
    [],
    []
);
const TL_SIDE_EFFECT_CLASS: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "side_effect_class",
    Attr,
    [],
    []
);
const TL_CHILD_RUN_COUNT: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "child_run_count",
    Attr,
    [],
    []
);
const TL_IS_BACKGROUND_CALL: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "is_background_call",
    Attr,
    [],
    []
);
const TL_INVOKE: Shape = shape!(
    "protocore.contracts.tools.Tool",
    "invoke",
    Async,
    ["context", "arguments"],
    []
);

const TR_REGISTER: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "register",
    Sync,
    ["tool"],
    []
);
const TR_UNREGISTER: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "unregister",
    Sync,
    ["name"],
    []
);
const TR_GET: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "get",
    Sync,
    ["name"],
    []
);
const TR_LIST_ALL: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "list_all",
    Sync,
    [],
    []
);
const TR_LIST_FOR_TENANT: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "list_for_tenant",
    Sync,
    ["tenant_id", "policy"],
    []
);
const TR_FILTER: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "filter_by_whitelist",
    Sync,
    ["names"],
    []
);
const TR_SEARCH: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "search",
    Sync,
    ["query"],
    ["top_k", "tenant_id", "whitelist", "policy", "retrieval"]
);
const TR_SURFACE: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "compute_effective_surface",
    Sync,
    ["tenant_id", "policy"],
    ["query", "top_k", "retrieval"]
);
const TR_DECLARE: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "declare_group",
    Sync,
    ["name", "description"],
    ["dynamic", "prefix", "load", "instructions"]
);
const TR_UNDECLARE: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "undeclare_group",
    Sync,
    ["name"],
    []
);
const TR_GROUPS: Shape = shape!(
    "protocore.contracts.tool_registry.IToolRegistry",
    "tool_groups",
    Sync,
    [],
    []
);

const RV_RANK: Shape = shape!(
    "protocore.contracts.tool_retrieval.IToolRetriever",
    "rank",
    Sync,
    ["query", "documents", "limit"],
    []
);
const SP_APPLIES: Shape = shape!(
    "protocore.runtime.tool_permission.IToolSafetyPolicy",
    "applies_to",
    Sync,
    ["side_effect_class"],
    []
);
const SP_EVALUATE: Shape = shape!(
    "protocore.runtime.tool_permission.IToolSafetyPolicy",
    "evaluate",
    Sync,
    ["tool", "arguments", "ctx"],
    []
);
const OS_STARTED: Shape = shape!(
    "protocore.contracts.tool_outcome.IToolOutcomeStore",
    "record_started",
    Async,
    ["record"],
    []
);
const OS_FINISHED: Shape = shape!(
    "protocore.contracts.tool_outcome.IToolOutcomeStore",
    "record_finished",
    Async,
    ["record"],
    []
);
const OS_LIST: Shape = shape!(
    "protocore.contracts.tool_outcome.IToolOutcomeStore",
    "list_run",
    Async,
    ["tenant_id", "run_id"],
    []
);
const OS_DISCARD: Shape = shape!(
    "protocore.contracts.tool_outcome.IToolOutcomeStore",
    "discard",
    Async,
    ["tenant_id", "run_id", "invocation_ids"],
    []
);
const DT_COUNT: Shape = shape!(
    "protocore.contracts.agent_dispatch.IDelegationTool",
    "child_run_count",
    Sync,
    ["arguments"],
    []
);
const DT_BACKGROUND: Shape = shape!(
    "protocore.contracts.agent_dispatch.IDelegationTool",
    "is_background_call",
    Sync,
    ["arguments"],
    []
);
const TT_INVOKE: Shape = shape!(
    "protocore.contracts.resilience.IToolTransport",
    "invoke",
    Async,
    ["spec"],
    []
);

/// A `Tool` of the host.
pub(crate) struct PyTool(pub(crate) HostObj);

/// What a missing attribute reads as.
struct Absent<T>(Option<T>);

impl<T: FromHost> FromHost for Absent<T> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Option::<T>::from_host(value).map(Absent)
    }
}

impl Tool for PyTool {
    fn name(&self, cx: &CallCx) -> Result<String, PortError> {
        self.0.call_sync(cx, &TL_NAME, Args::new())
    }
    fn definition(&self, cx: &CallCx) -> Result<ToolDefinition, PortError> {
        self.0.call_sync(cx, &TL_DEFINITION, Args::new())
    }
    fn evidence_producer(&self, cx: &CallCx) -> Result<Option<EvidenceProducerBinding>, PortError> {
        // `Tool.evidence_producer` is a property of the ABC, `None` by
        // default; a duck-typed tool may not carry it at all.
        match self
            .0
            .call_sync::<Absent<EvidenceProducerBinding>>(cx, &TL_EVIDENCE, Args::new())
        {
            Ok(v) => Ok(v.0),
            Err(err) if err.is_instance("builtins.AttributeError") => Ok(None),
            Err(err) => Err(err),
        }
    }
    fn untrusted(&self, cx: &CallCx) -> Result<bool, PortError> {
        // `is_untrusted_tool`: `getattr(tool, "output_trust", "trusted") ==
        // "untrusted"`.
        match self.0.call_sync::<AStr>(cx, &TL_UNTRUSTED, Args::new()) {
            Ok(v) => Ok(v.0.as_deref() == Some("untrusted")),
            Err(err) if err.is_instance("builtins.AttributeError") => Ok(false),
            Err(err) => Err(err),
        }
    }
    fn always_loaded(&self, cx: &CallCx) -> Result<bool, PortError> {
        // `bool(getattr(tool, "always_load", False))`.
        match self.0.call_sync::<Truthy>(cx, &TL_ALWAYS_LOAD, Args::new()) {
            Ok(v) => Ok(v.0),
            Err(err) if err.is_instance("builtins.AttributeError") => Ok(false),
            Err(err) => Err(err),
        }
    }
    fn tool_group(&self, cx: &CallCx) -> Result<Option<String>, PortError> {
        // `tool_group_of`: an explicit group counts only as a non-empty str.
        match self
            .0
            .call_sync::<OwnGroup>(cx, &TL_TOOL_GROUP, Args::new())
        {
            Ok(v) => Ok(v.0),
            Err(err) if err.is_instance("builtins.AttributeError") => Ok(None),
            Err(err) => Err(err),
        }
    }
    fn discovers_tools(&self, cx: &CallCx) -> Result<bool, PortError> {
        // `discovery_tool_names`: `own` is read only as a tuple, frozenset
        // or list, and holds the role by equality.
        match self
            .0
            .call_sync::<StatesDiscovery>(cx, &TL_TOOL_ROLES, Args::new())
        {
            Ok(v) => Ok(v.0),
            Err(err) if err.is_instance("builtins.AttributeError") => Ok(false),
            Err(err) => Err(err),
        }
    }
    fn is_concurrent_safe(&self, cx: &CallCx) -> Result<bool, PortError> {
        // `bool(getattr(tool, "is_concurrent_safe", False))`.
        self.attr_or(cx, &TL_CONCURRENT_SAFE, Truthy(false))
            .map(|v| v.0)
    }
    fn is_destructive(&self, cx: &CallCx) -> Result<bool, PortError> {
        // `bool(getattr(tool, "is_destructive", False))`.
        self.attr_or(cx, &TL_DESTRUCTIVE, Truthy(false))
            .map(|v| v.0)
    }
    fn should_defer(&self, cx: &CallCx) -> Result<bool, PortError> {
        // `getattr(tool, "should_defer", False) is True`.
        self.attr_or(cx, &TL_SHOULD_DEFER, IsTrue(false))
            .map(|v| v.0)
    }
    fn default_timeout_ms(&self, cx: &CallCx) -> Result<Option<Value>, PortError> {
        // `_coerce_non_negative_int(getattr(tool, "default_timeout_ms", None))`.
        self.attr_or(cx, &TL_DEFAULT_TIMEOUT_MS, NonNegativeInt(None))
            .map(|v| v.0)
    }
    fn side_effect_class(&self, cx: &CallCx) -> Result<Option<String>, PortError> {
        // `getattr(tool, "side_effect_class", None)` when it is a `str`.
        self.attr_or(cx, &TL_SIDE_EFFECT_CLASS, AStr(None))
            .map(|v| v.0)
    }
    fn as_delegation(&self, cx: &CallCx) -> Result<Option<Arc<dyn DelegationTool>>, PortError> {
        // `isinstance(tool, IDelegationTool)`: the Protocol is
        // `runtime_checkable`, so it holds when both members are present.
        let count = self.attr_or(cx, &TL_CHILD_RUN_COUNT, Present(false))?;
        let background = self.attr_or(cx, &TL_IS_BACKGROUND_CALL, Present(false))?;
        Ok((count.0 && background.0)
            .then(|| Arc::new(PyDelegationTool(self.0.clone())) as Arc<dyn DelegationTool>))
    }
    fn invoke<'a>(
        &'a self,
        cx: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        let handle = context.run_state.clone();
        let call = self.0.call_async_then(
            cx,
            &TL_INVOKE,
            Args::new().pos(context).pos(arguments),
            push_run_state(handle.clone()),
            pull_run_state(handle.clone()),
        );
        pull_on_error(cx, handle, call)
    }
    fn invoke_within<'a>(
        &'a self,
        cx: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
        timeout_seconds: f64,
    ) -> Option<PortFuture<'a, ToolResult>> {
        let handle = context.run_state.clone();
        let call = self.0.call_async_within_then(
            cx,
            &TL_INVOKE,
            Args::new().pos(context).pos(arguments),
            timeout_seconds,
            push_run_state(handle.clone()),
            pull_run_state(handle.clone()),
        );
        Some(pull_on_error(cx, handle, call))
    }
    fn host_object(&self) -> Option<HostValue> {
        Some(HostValue::new(PyHost(self.0.shared())))
    }
}

/// The run's state a host's tool is handed is the host's object, the one
/// `ctx.run_state` is: before the call it is given what the crate wrote
/// into its handle since the last push (the satisfied preconditions the
/// dispatch rehydrated from history, the streaks), so the tool reads what
/// the crate reads and the pull after the call does not take it back.
fn push_run_state(
    handle: Option<protocore::contracts::run_state::RunScopedState>,
) -> impl FnOnce(Python<'_>) -> PyResult<()> + Send + 'static {
    move |py| {
        use crate::bind::contracts_core::run_state::{host_state, push_native_writes};
        if let Some(handle) = handle
            && let Some(state) = host_state(py, &handle)
        {
            push_native_writes(&state, &handle)?;
        }
        Ok(())
    }
}

/// What the tool changed of the run's state reaches the crate's handle
/// again once it returned.
fn pull_run_state(
    handle: Option<protocore::contracts::run_state::RunScopedState>,
) -> impl FnOnce(Python<'_>) -> PyResult<()> + Send + 'static {
    move |py| {
        use crate::bind::contracts_core::run_state::{host_state, native_handle};
        if let Some(handle) = handle
            && let Some(state) = host_state(py, &handle)
        {
            native_handle(&state)?;
        }
        Ok(())
    }
}

/// A tool that raised changed the run's state as one that returned does:
/// the handle reads the host's object after a failed call too.
fn pull_on_error<'a>(
    cx: &CallCx,
    handle: Option<protocore::contracts::run_state::RunScopedState>,
    call: PortFuture<'static, ToolResult>,
) -> PortFuture<'a, ToolResult> {
    match handle {
        Some(handle) => Box::pin(PullOnError {
            call,
            cx: cx.fork(),
            handle,
        }),
        None => call,
    }
}

struct PullOnError {
    call: PortFuture<'static, ToolResult>,
    cx: CallCx,
    handle: protocore::contracts::run_state::RunScopedState,
}

impl std::future::Future for PullOnError {
    type Output = Result<ToolResult, PortError>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        task: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = &mut *self;
        let out = std::task::ready!(this.call.as_mut().poll(task));
        if let Err(error) = &out
            && let Err(unsynced) = this.handle.pull_from_host(&this.cx)
        {
            // The call failed already and fails with its own error; the
            // run state the tool wrote before it could not be read back.
            tracing::error!(
                target: "protocore.contracts.run_state",
                "the run state could not be read back after the tool failed ({error}): {unsynced}"
            );
        }
        std::task::Poll::Ready(out)
    }
}

impl protocore::exec::cancel::Interruptible for PullOnError {
    fn interrupt(mut self: std::pin::Pin<&mut Self>) {
        self.call.as_mut().interrupt();
    }
}

impl PyTool {
    /// `getattr(tool, name, default)`: an `AttributeError` reads as `absent`.
    fn attr_or<T: FromHost>(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        absent: T,
    ) -> Result<T, PortError> {
        match self.0.call_sync::<T>(cx, shape, Args::new()) {
            Ok(v) => Ok(v),
            Err(err) if err.is_instance("builtins.AttributeError") => Ok(absent),
            Err(err) => Err(err),
        }
    }
}

/// `value is True`.
struct IsTrue(bool);

impl FromHost for IsTrue {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(IsTrue(
            value.is(&*pyo3::types::PyBool::new(value.py(), true)),
        ))
    }
}

/// An attribute that is there, whatever it holds.
struct Present(bool);

impl FromHost for Present {
    fn from_host(_value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Present(true))
    }
}

/// `value` when it is a `str`.
struct AStr(Option<String>);

impl FromHost for AStr {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        match value.cast::<pyo3::types::PyString>() {
            Ok(text) => Ok(AStr(Some(text.to_str()?.to_owned()))),
            Err(_) => Ok(AStr(None)),
        }
    }
}

/// `_coerce_non_negative_int(value)` (`runtime/tool_dispatch.py`): `None`
/// for a `bool`, for what `int()` refuses with `TypeError`/`ValueError` and
/// for a negative number; an int past `i64` saturates.
struct NonNegativeInt(Option<Value>);

impl FromHost for NonNegativeInt {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        use pyo3::exceptions::{PyTypeError, PyValueError};
        use pyo3::types::{PyBool, PyInt};
        let py = value.py();
        if value.is_instance_of::<PyBool>() {
            return Ok(NonNegativeInt(None));
        }
        let coerced = match py.get_type::<PyInt>().call1((value,)) {
            Ok(v) => v,
            Err(err)
                if err.is_instance_of::<PyTypeError>(py)
                    || err.is_instance_of::<PyValueError>(py) =>
            {
                return Ok(NonNegativeInt(None));
            }
            Err(err) => return Err(err),
        };
        if coerced.lt(0)? {
            return Ok(NonNegativeInt(None));
        }
        let n = coerced.extract::<i64>().unwrap_or(i64::MAX);
        Ok(NonNegativeInt(Some(Value::from(n))))
    }
}

/// A `tool_group` attribute: the string when it is a non-empty `str`.
struct OwnGroup(Option<String>);

impl FromHost for OwnGroup {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        match value.cast::<pyo3::types::PyString>() {
            Ok(text) => {
                let text = text.to_str()?;
                Ok(OwnGroup((!text.is_empty()).then(|| text.to_owned())))
            }
            Err(_) => Ok(OwnGroup(None)),
        }
    }
}

/// A `tool_roles` attribute that is a tuple, frozenset or list holding the
/// `discovers_tools` role.
struct StatesDiscovery(bool);

impl FromHost for StatesDiscovery {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        use pyo3::types::{PyFrozenSet, PyList, PyTuple};
        if !(value.is_instance_of::<PyTuple>()
            || value.is_instance_of::<PyFrozenSet>()
            || value.is_instance_of::<PyList>())
        {
            return Ok(StatesDiscovery(false));
        }
        for role in value.try_iter()? {
            if role?.eq("discovers_tools")? {
                return Ok(StatesDiscovery(true));
            }
        }
        Ok(StatesDiscovery(false))
    }
}

/// `bool(value)`.
struct Truthy(bool);

impl FromHost for Truthy {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        value.is_truthy().map(Truthy)
    }
}

/// A tool as the host's registry takes it: its own object when it came from
/// the host.
impl ToHost for Arc<dyn Tool> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.host_object() {
            Some(v) => v.to_host(py),
            None => Err(waits_for_types(
                "protocore.contracts.tools.Tool (a native tool as a Python object)",
            )),
        }
    }
}

impl FromHost for Arc<dyn Tool> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        crate::compat::detect::tool(value)
    }
}

/// An `IToolRegistry` of the host.
pub(crate) struct PyToolRegistry(pub(crate) HostObj);

impl ToolRegistry for PyToolRegistry {
    fn register(&self, cx: &CallCx, tool: Arc<dyn Tool>) -> Result<(), PortError> {
        self.0.call_sync(cx, &TR_REGISTER, Args::new().pos(tool))
    }
    fn unregister(&self, cx: &CallCx, name: &str) -> Result<(), PortError> {
        self.0
            .call_sync(cx, &TR_UNREGISTER, Args::new().pos(name.to_owned()))
    }
    fn get(&self, cx: &CallCx, name: &str) -> Result<Option<Arc<dyn Tool>>, PortError> {
        self.0
            .call_sync(cx, &TR_GET, Args::new().pos(name.to_owned()))
    }
    fn list_all(&self, cx: &CallCx) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.0.call_sync(cx, &TR_LIST_ALL, Args::new())
    }
    fn list_for_tenant(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.0.call_sync(
            cx,
            &TR_LIST_FOR_TENANT,
            Args::new().pos(tenant_id.to_owned()).pos(policy.clone()),
        )
    }
    fn filter_by_whitelist(
        &self,
        cx: &CallCx,
        names: &[String],
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.0
            .call_sync(cx, &TR_FILTER, Args::new().pos(names.to_vec()))
    }
    fn search(
        &self,
        cx: &CallCx,
        query: &str,
        args: ToolSearchArgs<'_>,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.0.call_sync(
            cx,
            &TR_SEARCH,
            Args::new()
                .pos(query.to_owned())
                .kw("top_k", args.top_k)
                .kw("tenant_id", args.tenant_id.to_owned())
                .kw_opt("whitelist", args.whitelist.map(<[String]>::to_vec))
                .kw_opt("policy", args.policy.cloned())
                .kw_opt("retrieval", args.retrieval.cloned()),
        )
    }
    fn compute_effective_surface(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
        args: SurfaceArgs<'_>,
    ) -> Result<Vec<ToolDefinition>, PortError> {
        self.0.call_sync(
            cx,
            &TR_SURFACE,
            Args::new()
                .pos(tenant_id.to_owned())
                .pos(policy.clone())
                .kw("query", args.query.to_owned())
                .kw_opt("top_k", args.top_k)
                .kw_opt("retrieval", args.retrieval.cloned()),
        )
    }
    fn declare_group(&self, cx: &CallCx, group: GroupDeclaration) -> Result<(), PortError> {
        self.0.call_sync(
            cx,
            &TR_DECLARE,
            Args::new()
                .pos(group.name)
                .pos(group.description)
                .kw("dynamic", group.dynamic)
                .kw_opt("prefix", group.prefix)
                .kw("load", group.load)
                .kw("instructions", group.instructions),
        )
    }
    fn undeclare_group(&self, cx: &CallCx, name: &str) -> Result<(), PortError> {
        self.0
            .call_sync(cx, &TR_UNDECLARE, Args::new().pos(name.to_owned()))
    }
    fn tool_groups(&self, cx: &CallCx) -> Result<Vec<ToolGroup>, PortError> {
        self.0.call_sync(cx, &TR_GROUPS, Args::new())
    }
}

/// An `IToolRetriever` of the host.
pub(crate) struct PyToolRetriever(pub(crate) HostObj);

impl ToolRetriever for PyToolRetriever {
    fn rank(
        &self,
        cx: &CallCx,
        query: &str,
        documents: &[ToolDocument],
        limit: i64,
    ) -> Result<Vec<String>, PortError> {
        self.0.call_sync(
            cx,
            &RV_RANK,
            Args::new()
                .pos(query.to_owned())
                .pos(documents.to_vec())
                .pos(limit),
        )
    }
}

/// An `IToolSafetyPolicy` of the host.
pub(crate) struct PyToolSafetyPolicy(pub(crate) HostObj);

impl ToolSafetyPolicy for PyToolSafetyPolicy {
    fn applies_to(&self, cx: &CallCx, side_effect_class: &str) -> Result<bool, PortError> {
        self.0.call_sync(
            cx,
            &SP_APPLIES,
            Args::new().pos(side_effect_class.to_owned()),
        )
    }
    fn evaluate(
        &self,
        cx: &CallCx,
        tool: &Arc<dyn Tool>,
        arguments: &Map<String, Value>,
        ctx: &ToolContext,
    ) -> Result<ToolPermissionDecision, PortError> {
        self.0.call_sync(
            cx,
            &SP_EVALUATE,
            Args::new()
                .pos(tool.clone())
                .pos(arguments.clone())
                .pos(ctx.clone()),
        )
    }
}

/// An `IToolOutcomeStore` of the host.
pub(crate) struct PyToolOutcomeStore(pub(crate) HostObj);

impl ToolOutcomeStore for PyToolOutcomeStore {
    fn record_started<'a>(
        &'a self,
        cx: &CallCx,
        record: ToolInvocationRecord,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(cx, &OS_STARTED, Args::new().pos(record))
    }
    fn record_finished<'a>(
        &'a self,
        cx: &CallCx,
        record: ToolInvocationRecord,
    ) -> PortFuture<'a, bool> {
        self.0.call_async(cx, &OS_FINISHED, Args::new().pos(record))
    }
    fn list_run<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        run_id: &str,
    ) -> PortFuture<'a, Vec<ToolInvocationRecord>> {
        self.0.call_async(
            cx,
            &OS_LIST,
            Args::new().pos(tenant_id.to_owned()).pos(run_id.to_owned()),
        )
    }
    fn discard<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        run_id: &str,
        invocation_ids: Vec<String>,
    ) -> PortFuture<'a, ()> {
        self.0.call_async(
            cx,
            &OS_DISCARD,
            Args::new()
                .pos(tenant_id.to_owned())
                .pos(run_id.to_owned())
                .pos(invocation_ids),
        )
    }
}

/// An `IDelegationTool` of the host.
pub(crate) struct PyDelegationTool(pub(crate) HostObj);

impl DelegationTool for PyDelegationTool {
    fn child_run_count(
        &self,
        cx: &CallCx,
        arguments: &Map<String, Value>,
    ) -> Result<i64, PortError> {
        self.0
            .call_sync(cx, &DT_COUNT, Args::new().pos(arguments.clone()))
    }
    fn is_background_call(
        &self,
        cx: &CallCx,
        arguments: &Map<String, Value>,
    ) -> Result<bool, PortError> {
        self.0
            .call_sync(cx, &DT_BACKGROUND, Args::new().pos(arguments.clone()))
    }
}

/// An `IToolTransport` of the host.
pub(crate) struct PyToolTransport(pub(crate) HostObj);

impl ToolTransport for PyToolTransport {
    fn invoke<'a>(&'a self, cx: &CallCx, spec: TransportCallSpec) -> PortFuture<'a, HostValue> {
        self.0.call_async(cx, &TT_INVOKE, Args::new().pos(spec))
    }
}

pub(crate) const SHAPES: &[Shape] = &[
    TL_NAME,
    TL_DEFINITION,
    TL_EVIDENCE,
    TL_UNTRUSTED,
    TL_ALWAYS_LOAD,
    TL_TOOL_GROUP,
    TL_TOOL_ROLES,
    TL_CONCURRENT_SAFE,
    TL_DESTRUCTIVE,
    TL_SHOULD_DEFER,
    TL_DEFAULT_TIMEOUT_MS,
    TL_SIDE_EFFECT_CLASS,
    TL_CHILD_RUN_COUNT,
    TL_IS_BACKGROUND_CALL,
    TL_INVOKE,
    TR_REGISTER,
    TR_UNREGISTER,
    TR_GET,
    TR_LIST_ALL,
    TR_LIST_FOR_TENANT,
    TR_FILTER,
    TR_SEARCH,
    TR_SURFACE,
    TR_DECLARE,
    TR_UNDECLARE,
    TR_GROUPS,
    RV_RANK,
    SP_APPLIES,
    SP_EVALUATE,
    OS_STARTED,
    OS_FINISHED,
    OS_LIST,
    OS_DISCARD,
    DT_COUNT,
    DT_BACKGROUND,
    TT_INVOKE,
];
