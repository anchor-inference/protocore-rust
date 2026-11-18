// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tools and what decides about them: `Tool`, `IToolRegistry`,
//! `IToolRetriever`, `IToolSafetyPolicy`, `IToolOutcomeStore`,
//! `IDelegationTool`, `IToolTransport`.

use std::sync::Arc;

use serde_json::{Map, Value};

use super::contract::{
    EvidenceProducerBinding, RetrievalSettings, ToolContext, ToolDefinition, ToolDocument,
    ToolGroup, ToolInvocationRecord, ToolPermissionDecision, ToolResult, ToolVisibilityPolicy,
    TransportCallSpec,
};
use super::drive::CallCx;
use super::{HostValue, PortError, PortFuture};

/// `Tool` (`contracts/tools.py:169`, an ABC).
pub trait Tool: Send + Sync {
    /// `name` (`:198`) — sync property.
    fn name(&self, cx: &CallCx) -> Result<String, PortError>;
    /// `definition` (`:203`) — sync property.
    fn definition(&self, cx: &CallCx) -> Result<ToolDefinition, PortError>;
    /// `evidence_producer` (`:187`) — sync property, `None` by default.
    fn evidence_producer(&self, cx: &CallCx) -> Result<Option<EvidenceProducerBinding>, PortError> {
        let _ = cx;
        Ok(None)
    }
    /// `is_untrusted_tool(tool)` (`:222`): the class attribute `untrusted`,
    /// read with `getattr`, `False` when absent.
    fn untrusted(&self, cx: &CallCx) -> Result<bool, PortError> {
        let _ = cx;
        Ok(false)
    }
    /// `async def invoke(context, arguments) -> ToolResult` (`:207`).
    fn invoke<'a>(
        &'a self,
        cx: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult>;
    /// `await asyncio.wait_for(tool.invoke(context, arguments), timeout)`
    /// timed by the host's own loop, for a tool of the host: the loop's
    /// timer cancels the call in the same step it fires, as the reference's
    /// does, and the call raises `TimeoutError`. `None` (the default): the
    /// caller times [`invoke`](Self::invoke) itself.
    fn invoke_within<'a>(
        &'a self,
        cx: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
        timeout_seconds: f64,
    ) -> Option<PortFuture<'a, ToolResult>> {
        let _ = (cx, context, arguments, timeout_seconds);
        None
    }
    /// The host object behind the tool, when there is one (identity across
    /// the boundary: `registry.get(n) is tool`).
    fn host_object(&self) -> Option<HostValue> {
        None
    }
    /// `search_hint`: words joined to the tool's discovery corpus and never
    /// sent to the model. The registry reads it off the class with
    /// `getattr(tool, "search_hint", "")` (`runtime/tool_registry.py`), so
    /// a tool without one has `""`.
    fn search_hint(&self) -> &str {
        ""
    }
    /// `always_load`: the tool stays on the surface past the per-message
    /// clip. Read as `bool(getattr(tool, "always_load", False))`.
    fn always_load(&self) -> bool {
        false
    }
    /// `always_load` as the deferral reads it off a host's tool:
    /// `bool(getattr(tool, "always_load", False))`.
    fn always_loaded(&self, cx: &CallCx) -> Result<bool, PortError> {
        let _ = cx;
        Ok(self.always_load())
    }
    /// The optional `tool_group` attribute (`getattr(tool, "tool_group",
    /// "")`): the group the tool names for itself. `None` when it has none
    /// or the attribute is not a string.
    fn tool_group(&self, cx: &CallCx) -> Result<Option<String>, PortError> {
        let _ = cx;
        Ok(None)
    }
    /// Whether the tool's own `tool_roles` (a tuple, frozenset or list)
    /// include `discovers_tools` (`getattr(tool, "tool_roles", ())`).
    fn discovers_tools(&self, cx: &CallCx) -> Result<bool, PortError> {
        let _ = cx;
        Ok(false)
    }
    /// `bool(getattr(tool, "is_concurrent_safe", False))`: the tool may run
    /// beside its siblings of one message (`runtime/query.py`,
    /// `_is_parallel_safe_tool`).
    fn is_concurrent_safe(&self, cx: &CallCx) -> Result<bool, PortError> {
        let _ = cx;
        Ok(false)
    }
    /// `bool(getattr(tool, "is_destructive", False))`.
    fn is_destructive(&self, cx: &CallCx) -> Result<bool, PortError> {
        let _ = cx;
        Ok(false)
    }
    /// `getattr(tool, "should_defer", False) is True` - the tool owns its own
    /// clock (`runtime/tool_dispatch.py`, `_resolve_tool_timeout_seconds`).
    fn should_defer(&self, cx: &CallCx) -> Result<bool, PortError> {
        let _ = cx;
        Ok(false)
    }
    /// `getattr(tool, "default_timeout_ms", None)` as a JSON value (`None`
    /// when absent); the dispatcher coerces it.
    fn default_timeout_ms(&self, cx: &CallCx) -> Result<Option<Value>, PortError> {
        let _ = cx;
        Ok(None)
    }
    /// `getattr(tool, "side_effect_class", None)` when it is a `str`.
    fn side_effect_class(&self, cx: &CallCx) -> Result<Option<String>, PortError> {
        let _ = cx;
        Ok(None)
    }
    /// `tool if isinstance(tool, IDelegationTool) else None`
    /// (`runtime/query.py`, `_tool_is_delegation` / `_delegation_tool`).
    fn as_delegation(&self, cx: &CallCx) -> Result<Option<Arc<dyn DelegationTool>>, PortError> {
        let _ = cx;
        Ok(None)
    }
}

/// `IToolRegistry` (`contracts/tool_registry.py:298`). Every method is sync.
pub trait ToolRegistry: Send + Sync {
    /// `register(tool)` (`:301`).
    fn register(&self, cx: &CallCx, tool: Arc<dyn Tool>) -> Result<(), PortError>;
    /// `unregister(name)` (`:305`).
    fn unregister(&self, cx: &CallCx, name: &str) -> Result<(), PortError>;
    /// `get(name) -> Tool | None` (`:309`).
    fn get(&self, cx: &CallCx, name: &str) -> Result<Option<Arc<dyn Tool>>, PortError>;
    /// `list_all()` (`:313`).
    fn list_all(&self, cx: &CallCx) -> Result<Vec<Arc<dyn Tool>>, PortError>;
    /// `list_for_tenant(tenant_id, policy)` (`:320`).
    fn list_for_tenant(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError>;
    /// `filter_by_whitelist(names)` (`:328`).
    fn filter_by_whitelist(
        &self,
        cx: &CallCx,
        names: &[String],
    ) -> Result<Vec<Arc<dyn Tool>>, PortError>;
    /// `search(query, *, top_k, tenant_id="", whitelist=None, policy=None,
    /// retrieval=None)` (`:338`).
    fn search(
        &self,
        cx: &CallCx,
        query: &str,
        args: ToolSearchArgs<'_>,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError>;
    /// `compute_effective_surface(tenant_id, policy, *, query="", top_k=None,
    /// retrieval=None) -> Sequence[ToolDefinition]` (`:360`).
    fn compute_effective_surface(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
        args: SurfaceArgs<'_>,
    ) -> Result<Vec<ToolDefinition>, PortError>;
    /// `declare_group(name, description, *, dynamic=False, prefix=None,
    /// load="auto", instructions="")` (`:380`).
    fn declare_group(&self, cx: &CallCx, group: GroupDeclaration) -> Result<(), PortError>;
    /// `undeclare_group(name)` (`:398`).
    fn undeclare_group(&self, cx: &CallCx, name: &str) -> Result<(), PortError>;
    /// `tool_groups()` (`:408`).
    fn tool_groups(&self, cx: &CallCx) -> Result<Vec<ToolGroup>, PortError>;
}

/// The keyword arguments of `IToolRegistry.search`, with the pin's defaults.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ToolSearchArgs<'a> {
    /// At most this many tools.
    pub top_k: i64,
    /// `""` by default.
    pub tenant_id: &'a str,
    /// The only tool names that may be returned; `None` is any.
    pub whitelist: Option<&'a [String]>,
    /// The visibility policy that hides tools from the search.
    pub policy: Option<&'a ToolVisibilityPolicy>,
    /// The ranking settings; `None` is the registry's default.
    pub retrieval: Option<&'a RetrievalSettings>,
}

/// The keyword arguments of `IToolRegistry.compute_effective_surface`.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct SurfaceArgs<'a> {
    /// `""` by default.
    pub query: &'a str,
    /// How many deferred tools retrieval adds; `None` is the registry's default.
    pub top_k: Option<i64>,
    /// The ranking settings; `None` is the registry's default.
    pub retrieval: Option<&'a RetrievalSettings>,
}

/// The arguments of `IToolRegistry.declare_group`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GroupDeclaration {
    /// The group's name.
    pub name: String,
    /// What the group's tools are for, as the model reads it.
    pub description: String,
    /// Whether the group's tools are named when it loads (a dynamic group) rather than declared up
    /// front.
    pub dynamic: bool,
    /// The prefix of the names of a dynamic group's tools.
    pub prefix: Option<String>,
    /// When the group loads (`eager`, `on_demand`, ...).
    pub load: String,
    /// Instructions put into the prompt when the group loads.
    pub instructions: String,
}

impl GroupDeclaration {
    /// The pin's defaults: `dynamic=False, prefix=None, load="auto",
    /// instructions=""`.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            dynamic: false,
            prefix: None,
            load: "auto".to_owned(),
            instructions: String::new(),
        }
    }
}

/// `IToolRetriever` (`contracts/tool_retrieval.py:71`).
pub trait ToolRetriever: Send + Sync {
    /// `rank(query, documents, limit) -> Sequence[str]` (`:80`) — sync.
    fn rank(
        &self,
        cx: &CallCx,
        query: &str,
        documents: &[ToolDocument],
        limit: i64,
    ) -> Result<Vec<String>, PortError>;
}

/// `IToolSafetyPolicy` (`runtime/tool_permission.py:184`). Both sync.
pub trait ToolSafetyPolicy: Send + Sync {
    /// `applies_to(side_effect_class) -> bool` (`:193`).
    fn applies_to(&self, cx: &CallCx, side_effect_class: &str) -> Result<bool, PortError>;
    /// `evaluate(tool, arguments, ctx) -> ToolPermissionDecision` (`:197`).
    fn evaluate(
        &self,
        cx: &CallCx,
        tool: &Arc<dyn Tool>,
        arguments: &Map<String, Value>,
        ctx: &ToolContext,
    ) -> Result<ToolPermissionDecision, PortError>;
}

/// `IToolOutcomeStore` (`contracts/tool_outcome.py:82`).
pub trait ToolOutcomeStore: Send + Sync {
    /// `async def record_started(record)` (`:85`).
    fn record_started<'a>(
        &'a self,
        cx: &CallCx,
        record: ToolInvocationRecord,
    ) -> PortFuture<'a, ()>;
    /// `async def record_finished(record) -> bool` (`:95`).
    fn record_finished<'a>(
        &'a self,
        cx: &CallCx,
        record: ToolInvocationRecord,
    ) -> PortFuture<'a, bool>;
    /// `async def list_run(tenant_id, run_id)` (`:106`).
    fn list_run<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        run_id: &str,
    ) -> PortFuture<'a, Vec<ToolInvocationRecord>>;
    /// `async def discard(tenant_id, run_id, invocation_ids)` (`:110`).
    fn discard<'a>(
        &'a self,
        cx: &CallCx,
        tenant_id: &str,
        run_id: &str,
        invocation_ids: Vec<String>,
    ) -> PortFuture<'a, ()>;
}

/// `IDelegationTool` (`contracts/agent_dispatch.py:31`). Both sync.
pub trait DelegationTool: Send + Sync {
    /// `child_run_count(arguments) -> int` (`:46`).
    fn child_run_count(
        &self,
        cx: &CallCx,
        arguments: &Map<String, Value>,
    ) -> Result<i64, PortError>;
    /// `is_background_call(arguments) -> bool` (`:54`).
    fn is_background_call(
        &self,
        cx: &CallCx,
        arguments: &Map<String, Value>,
    ) -> Result<bool, PortError>;
}

/// `IToolTransport` (`contracts/resilience.py:416`).
pub trait ToolTransport: Send + Sync {
    /// `async def invoke(spec) -> Any` (`:447`).
    fn invoke<'a>(&'a self, cx: &CallCx, spec: TransportCallSpec) -> PortFuture<'a, HostValue>;
}
