// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which lane a Python object takes when it becomes a port.
//!
//! * **native** - an instance of a native class of the extension (or of a
//!   Python subclass of one) that overrides none of the port's methods: the
//!   turn calls the crate's implementation, without the GIL;
//! * **partial** - such an instance with some of the port's methods
//!   overridden, by its Python subclass or on the instance itself
//!   (`monkeypatch.setattr(obj, "m", f)`): the overridden methods go to the
//!   host through the trampoline, the others stay native;
//! * **compat** - any other object: every method goes to the host (duck
//!   typing, [`super::host::HostObj`]).
//!
//! A method counts as overridden when `type(obj).m is not Native.m`, or when
//! `m` is in `obj.__dict__`. A native class that lets its instances take
//! attributes routes `__setattr__`/`__delattr__` through
//! [`OverrideWatch::touched`]; a native or partial port then re-reads its
//! overrides at the next call after an attribute changed, so a monkeypatch
//! applied after the object was handed to the engine is seen - and undone -
//! as in the reference, which looks the method up at every call. Without
//! that change the routing costs one atomic load per call.
//!
//! The native classes are registered by the areas that build them
//! ([`register_native`], from their `register()`); a class not registered is
//! simply a host object.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use protocore::ports::background::BackgroundTaskPool;
use protocore::ports::drive::{CancelEventPort, EventStream};
use protocore::ports::hooks::{HookManager, LifecycleRegistry};
use protocore::ports::llm::{LlmProvider, ProviderChain};
use protocore::ports::mcp::McpTransport;
use protocore::ports::policy::{
    CacheObserver, ReasoningEffortClassifier, RequestManifestSink, ResilienceClassifier,
    TurnContextProvider, TurnPolicy,
};
use protocore::ports::prompts::PromptTemplateProvider;
use protocore::ports::stores::{
    AgentDispatch, BlobStore, ConstantsProvider, Memory, MemoryContentScanner, MemoryWritePolicy,
    RunRefusedCallCounter, RunStore, RunToolErrorCounter, SearchIndex, SessionStore, SkillStore,
    TodoStorage, Workspace,
};
use protocore::ports::tools::{
    DelegationTool, Tool, ToolOutcomeStore, ToolRegistry, ToolRetriever, ToolSafetyPolicy,
    ToolTransport,
};
use pyo3::prelude::*;

use super::host::HostObj;
pub(crate) use super::native::*;
use super::ports::{
    background as bg, events as ev, hooks as hk, llm as lm, policy as po, stores as st, tools as tl,
};

fn compat<T>(made: T) -> T {
    MADE_COMPAT.fetch_add(1, Ordering::Relaxed);
    made
}

// ---------------------------------------------------- partial port adapters

/// `IPromptTemplateProvider`: `render`.
impl PromptTemplateProvider for Routed<dyn PromptTemplateProvider, ev::PyPromptProvider> {
    fn render(
        &self,
        cx: &protocore::ports::drive::CallCx,
        name: &str,
        context: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<String, protocore::ports::PortError> {
        match self.pick(0) {
            Pick::Native(p) => p.render(cx, name, context),
            Pick::Host(h) => h.render(cx, name, context),
        }
    }
}

/// `ILLMProvider`, `IRequestTokenCounter` and `IVisionCapability` of a native
/// provider some of whose methods the host overrode: the indices are those of
/// [`LLM_METHODS`].
impl LlmProvider for Routed<dyn LlmProvider, lm::PyLlmProvider> {
    fn stream_with_tools<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
        request: protocore::ports::contract::LLMRequest,
    ) -> protocore::ports::PortFuture<'a, protocore::ports::llm::ProviderStream> {
        match self.pick(0) {
            Pick::Native(p) => p.stream_with_tools(cx, request),
            Pick::Host(h) => h.stream_with_tools(cx, request),
        }
    }
    fn stream_with_tools_shared<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
        request: std::sync::Arc<protocore::ports::contract::LLMRequest>,
    ) -> protocore::ports::PortFuture<'a, protocore::ports::llm::ProviderStream> {
        match self.pick(0) {
            Pick::Native(p) => p.stream_with_tools_shared(cx, request),
            Pick::Host(h) => h.stream_with_tools_shared(cx, request),
        }
    }
    fn complete_structured<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
        request: protocore::ports::contract::LLMRequest,
        response_schema: serde_json::Map<String, serde_json::Value>,
    ) -> protocore::ports::PortFuture<'a, protocore::ports::contract::LLMResponse> {
        match self.pick(1) {
            Pick::Native(p) => p.complete_structured(cx, request, response_schema),
            Pick::Host(h) => h.complete_structured(cx, request, response_schema),
        }
    }
    fn complete_text<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
        request: protocore::ports::contract::LLMRequest,
    ) -> protocore::ports::PortFuture<'a, protocore::ports::contract::LLMResponse> {
        match self.pick(2) {
            Pick::Native(p) => p.complete_text(cx, request),
            Pick::Host(h) => h.complete_text(cx, request),
        }
    }
    fn count_tokens(
        &self,
        cx: &protocore::ports::drive::CallCx,
        text: &str,
        model: Option<&str>,
    ) -> Result<i64, protocore::ports::PortError> {
        match self.pick(3) {
            Pick::Native(p) => p.count_tokens(cx, text, model),
            Pick::Host(h) => h.count_tokens(cx, text, model),
        }
    }
    fn request_token_counter(&self) -> Option<&dyn protocore::ports::llm::RequestTokenCounter> {
        Some(self)
    }
    fn vision(&self) -> Option<&dyn protocore::ports::llm::VisionCapability> {
        Some(self)
    }
    fn host_object(&self) -> Option<protocore::ports::HostValue> {
        self.host.host_object()
    }
}

impl protocore::ports::llm::RequestTokenCounter for Routed<dyn LlmProvider, lm::PyLlmProvider> {
    fn count_request_tokens<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
        request: protocore::ports::contract::LLMRequest,
    ) -> protocore::ports::PortFuture<'a, Option<i64>> {
        match self.pick(4) {
            Pick::Native(p) => match p.request_token_counter() {
                Some(counter) => counter.count_request_tokens(cx, request),
                None => protocore::ports::ready(Ok(None)),
            },
            Pick::Host(h) => h.count_request_tokens(cx, request),
        }
    }
}

impl protocore::ports::llm::VisionCapability for Routed<dyn LlmProvider, lm::PyLlmProvider> {
    fn vision_support(
        &self,
        cx: &protocore::ports::drive::CallCx,
        model: Option<&str>,
    ) -> Result<protocore::ports::contract::VisionSupport, protocore::ports::PortError> {
        match self.pick(5) {
            Pick::Native(p) => match p.vision() {
                Some(vision) => vision.vision_support(cx, model),
                None => Ok(Default::default()),
            },
            Pick::Host(h) => h.vision_support(cx, model),
        }
    }
}

impl McpTransport for Routed<dyn McpTransport, ev::PyMcpTransport> {
    fn open<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
    ) -> protocore::ports::PortFuture<'a, ()> {
        match self.pick(0) {
            Pick::Native(p) => p.open(cx),
            Pick::Host(h) => h.open(cx),
        }
    }
    fn send<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
        message: serde_json::Map<String, serde_json::Value>,
    ) -> protocore::ports::PortFuture<'a, ()> {
        match self.pick(1) {
            Pick::Native(p) => p.send(cx, message),
            Pick::Host(h) => h.send(cx, message),
        }
    }
    fn receive<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
    ) -> protocore::ports::PortFuture<'a, serde_json::Map<String, serde_json::Value>> {
        match self.pick(2) {
            Pick::Native(p) => p.receive(cx),
            Pick::Host(h) => h.receive(cx),
        }
    }
    fn negotiated(
        &self,
        cx: &protocore::ports::drive::CallCx,
        protocol_version: &str,
    ) -> Result<(), protocore::ports::PortError> {
        match self.pick(3) {
            Pick::Native(p) => p.negotiated(cx, protocol_version),
            Pick::Host(h) => h.negotiated(cx, protocol_version),
        }
    }
    fn close<'a>(
        &'a self,
        cx: &protocore::ports::drive::CallCx,
    ) -> protocore::ports::PortFuture<'a, ()> {
        match self.pick(4) {
            Pick::Native(p) => p.close(cx),
            Pick::Host(h) => h.close(cx),
        }
    }
}

// -------------------------------------------------------- classification

/// `obj` as a prompt provider, and the lane it took.
pub(crate) fn prompt_provider(obj: &Bound<'_, PyAny>) -> (Arc<dyn PromptTemplateProvider>, Lane) {
    if let Some((routed, lane)) = routed::<dyn PromptTemplateProvider, _>(
        obj,
        "protocore.contracts.prompts.IPromptTemplateProvider",
        |o| ev::PyPromptProvider(HostObj::new(o)),
    ) {
        return (Arc::new(routed), lane);
    }
    (
        compat(Arc::new(ev::PyPromptProvider(HostObj::new(obj)))),
        Lane::Compat,
    )
}

/// `obj` as an MCP transport, and the lane it took.
pub(crate) fn mcp_transport(obj: &Bound<'_, PyAny>) -> (Arc<dyn McpTransport>, Lane) {
    if let Some((routed, lane)) =
        routed::<dyn McpTransport, _>(obj, "protocore.mcp.session.McpTransport", |o| {
            ev::PyMcpTransport(HostObj::new(o))
        })
    {
        return (Arc::new(routed), lane);
    }
    (
        compat(Arc::new(ev::PyMcpTransport(HostObj::new(obj)))),
        Lane::Compat,
    )
}

/// `obj` as a model provider, and the lane it took.
pub(crate) fn llm_provider_lane(obj: &Bound<'_, PyAny>) -> (Arc<dyn LlmProvider>, Lane) {
    if let Some((routed, lane)) = routed::<dyn LlmProvider, _>(
        obj,
        "protocore.contracts.llm.ILLMProvider",
        lm::PyLlmProvider::new,
    ) {
        return (Arc::new(routed), lane);
    }
    (compat(Arc::new(lm::PyLlmProvider::new(obj))), Lane::Compat)
}

/// A model provider: the native one without the GIL, any other through the host.
pub(crate) fn llm_provider(obj: &Bound<'_, PyAny>) -> Arc<dyn LlmProvider> {
    llm_provider_lane(obj).0
}

/// Ports with no native class yet: every object is a host object.
macro_rules! compat_only {
    ($($(#[$doc:meta])* $name:ident -> $port:path = $make:expr;)*) => {$(
        $(#[$doc])*
        pub(crate) fn $name(obj: &Bound<'_, PyAny>) -> Arc<dyn $port> {
            let make: fn(&Bound<'_, PyAny>) -> Arc<dyn $port> = $make;
            compat(make(obj))
        }
    )*};
}

compat_only! {
    provider_chain -> ProviderChain = |o| Arc::new(lm::PyProviderChain(HostObj::new(o)));
    tool_registry -> ToolRegistry = |o| Arc::new(tl::PyToolRegistry(HostObj::new(o)));
    tool_retriever -> ToolRetriever = |o| Arc::new(tl::PyToolRetriever(HostObj::new(o)));
    tool_safety_policy -> ToolSafetyPolicy = |o| Arc::new(tl::PyToolSafetyPolicy(HostObj::new(o)));
    tool_outcome_store -> ToolOutcomeStore = |o| Arc::new(tl::PyToolOutcomeStore(HostObj::new(o)));
    delegation_tool -> DelegationTool = |o| Arc::new(tl::PyDelegationTool(HostObj::new(o)));
    tool_transport -> ToolTransport = |o| Arc::new(tl::PyToolTransport(HostObj::new(o)));
    hook_manager -> HookManager = |o| Arc::new(hk::PyHookManager(HostObj::new(o)));
    lifecycle_registry -> LifecycleRegistry = |o| Arc::new(hk::PyLifecycleRegistry(HostObj::new(o)));
    turn_policy -> TurnPolicy = |o| Arc::new(po::PyTurnPolicy(HostObj::new(o)));
    resilience_classifier -> ResilienceClassifier = |o| Arc::new(po::PyResilienceClassifier(HostObj::new(o)));
    cache_observer -> CacheObserver = |o| Arc::new(po::PyCacheObserver(HostObj::new(o)));
    request_manifest_sink -> RequestManifestSink = |o| Arc::new(po::PyRequestManifestSink(HostObj::new(o)));
    reasoning_effort_classifier -> ReasoningEffortClassifier = |o| Arc::new(po::PyReasoningEffortClassifier(HostObj::new(o)));
    turn_context_provider -> TurnContextProvider = |o| Arc::new(po::PyTurnContextProvider(HostObj::new(o)));
    background_pool -> BackgroundTaskPool = |o| Arc::new(bg::PyWorkPool(HostObj::new(o)));
    work_pool -> protocore::ports::background::WorkPool = |o| Arc::new(bg::PyWorkPool(HostObj::new(o)));
    event_stream -> EventStream = |o| Arc::new(ev::PyEventStream(HostObj::new(o)));
    cancel_event -> CancelEventPort = |o| Arc::new(ev::PyCancelEvent(HostObj::new(o)));
    skill_store -> SkillStore = |o| Arc::new(st::PySkillStore(HostObj::new(o)));
    blob_store -> BlobStore = |o| Arc::new(st::PyBlobStore(HostObj::new(o)));
    run_store -> RunStore = |o| Arc::new(st::PyRunStore(HostObj::new(o)));
    run_tool_error_counter -> RunToolErrorCounter = |o| Arc::new(st::PyRunToolErrorCounter(HostObj::new(o)));
    run_refused_call_counter -> RunRefusedCallCounter = |o| Arc::new(st::PyRunRefusedCallCounter(HostObj::new(o)));
    session_store -> SessionStore = |o| Arc::new(st::PySessionStore(HostObj::new(o)));
    todo_storage -> TodoStorage = |o| Arc::new(st::PyTodoStorage(HostObj::new(o)));
    search_index -> SearchIndex = |o| Arc::new(st::PySearchIndex(HostObj::new(o)));
    memory -> Memory = |o| Arc::new(st::PyMemory { provenance: st::accepts_provenance(o), host: HostObj::new(o) });
    memory_write_policy -> MemoryWritePolicy = |o| Arc::new(st::PyMemoryWritePolicy(HostObj::new(o)));
    memory_content_scanner -> MemoryContentScanner = |o| Arc::new(st::PyMemoryContentScanner(HostObj::new(o)));
    workspace -> Workspace = |o| Arc::new(st::PyWorkspace(HostObj::new(o)));
    agent_dispatch -> AgentDispatch = |o| Arc::new(st::PyAgentDispatch(HostObj::new(o)));
    constants_provider -> ConstantsProvider = |o| Arc::new(st::PyConstantsProvider(HostObj::new(o)));
}

/// A provider the host hands back (`IProviderChain.current()`).
pub(crate) fn llm(obj: &Bound<'_, PyAny>) -> PyResult<Arc<dyn LlmProvider>> {
    Ok(llm_provider(obj))
}

/// A tool the host's registry hands back.
pub(crate) fn tool(obj: &Bound<'_, PyAny>) -> PyResult<Arc<dyn Tool>> {
    Ok(compat(Arc::new(tl::PyTool(HostObj::new(obj)))))
}

/// A port made of a host object, of whichever trait its Protocol names.
pub(crate) type AnyPort = Box<dyn std::any::Any + Send + Sync>;

macro_rules! table {
    ($($proto:literal => $port:path : |$o:ident| $make:expr;)*) => {
        /// Every Protocol of the pin a host object can stand in for, and how
        /// it becomes the port (`Box<Arc<dyn Port>>`) with its lane.
        pub(crate) const PORTS: &[(&str, fn(&Bound<'_, PyAny>) -> (AnyPort, Lane))] = &[$(
            ($proto, |$o| {
                let (port, lane): (Arc<dyn $port>, Lane) = $make;
                (Box::new(port), lane)
            }),
        )*];
    };
}

table! {
    "protocore.contracts.llm.ILLMProvider" => LlmProvider: |o| llm_provider_lane(o);
    "protocore.contracts.llm.IProviderChain" => ProviderChain: |o| (provider_chain(o), Lane::Compat);
    "protocore.contracts.tools.Tool" => Tool: |o| (Arc::new(tl::PyTool(HostObj::new(o))), Lane::Compat);
    "protocore.contracts.tool_registry.IToolRegistry" => ToolRegistry: |o| (tool_registry(o), Lane::Compat);
    "protocore.contracts.tool_retrieval.IToolRetriever" => ToolRetriever: |o| (tool_retriever(o), Lane::Compat);
    "protocore.runtime.tool_permission.IToolSafetyPolicy" => ToolSafetyPolicy: |o| (tool_safety_policy(o), Lane::Compat);
    "protocore.contracts.tool_outcome.IToolOutcomeStore" => ToolOutcomeStore: |o| (tool_outcome_store(o), Lane::Compat);
    "protocore.contracts.agent_dispatch.IDelegationTool" => DelegationTool: |o| (delegation_tool(o), Lane::Compat);
    "protocore.contracts.resilience.IToolTransport" => ToolTransport: |o| (tool_transport(o), Lane::Compat);
    "protocore.contracts.hooks.IHookManager" => HookManager: |o| (hook_manager(o), Lane::Compat);
    "protocore.contracts.middleware.ILifecycleRegistry" => LifecycleRegistry: |o| (lifecycle_registry(o), Lane::Compat);
    "protocore.contracts.turn_policy.ITurnPolicy" => TurnPolicy: |o| (turn_policy(o), Lane::Compat);
    "protocore.contracts.resilience.IResilienceClassifier" => ResilienceClassifier: |o| (resilience_classifier(o), Lane::Compat);
    "protocore.contracts.observability.CacheObserverProtocol" => CacheObserver: |o| (cache_observer(o), Lane::Compat);
    "protocore.contracts.observability.IRequestManifestSink" => RequestManifestSink: |o| (request_manifest_sink(o), Lane::Compat);
    "protocore.contracts.reasoning_effort.IReasoningEffortClassifier" => ReasoningEffortClassifier: |o| (reasoning_effort_classifier(o), Lane::Compat);
    "protocore.contracts.turn_context.ITurnContextProvider" => TurnContextProvider: |o| (turn_context_provider(o), Lane::Compat);
    "protocore.contracts.prompts.IPromptTemplateProvider" => PromptTemplateProvider: |o| prompt_provider(o);
    "protocore.mcp.session.McpTransport" => McpTransport: |o| mcp_transport(o);
    "protocore.contracts.background.IBackgroundTaskPool" => BackgroundTaskPool: |o| (background_pool(o), Lane::Compat);
    "protocore.contracts.background.IWorkPool" => protocore::ports::background::WorkPool: |o| (work_pool(o), Lane::Compat);
    "protocore.contracts.events.IEventStream" => EventStream: |o| (event_stream(o), Lane::Compat);
    "asyncio.locks.Event" => CancelEventPort: |o| (cancel_event(o), Lane::Compat);
    "protocore.contracts.skills.ISkillStore" => SkillStore: |o| (skill_store(o), Lane::Compat);
    "protocore.contracts.blob.IBlobStore" => BlobStore: |o| (blob_store(o), Lane::Compat);
    "protocore.contracts.run.IRunStore" => RunStore: |o| (run_store(o), Lane::Compat);
    "protocore.contracts.run.IRunToolErrorCounter" => RunToolErrorCounter: |o| (run_tool_error_counter(o), Lane::Compat);
    "protocore.contracts.run.IRunRefusedCallCounter" => RunRefusedCallCounter: |o| (run_refused_call_counter(o), Lane::Compat);
    "protocore.contracts.session.ISessionStore" => SessionStore: |o| (session_store(o), Lane::Compat);
    "protocore.contracts.todo.ITodoStorage" => TodoStorage: |o| (todo_storage(o), Lane::Compat);
    "protocore.contracts.search.ISearchIndex" => SearchIndex: |o| (search_index(o), Lane::Compat);
    "protocore.contracts.memory.IMemory" => Memory: |o| (memory(o), Lane::Compat);
    "protocore.contracts.memory.IMemoryWritePolicy" => MemoryWritePolicy: |o| (memory_write_policy(o), Lane::Compat);
    "protocore.contracts.memory.IMemoryContentScanner" => MemoryContentScanner: |o| (memory_content_scanner(o), Lane::Compat);
    "protocore.contracts.workspace.IWorkspace" => Workspace: |o| (workspace(o), Lane::Compat);
    "protocore.contracts.agent_dispatch.IAgentDispatch" => AgentDispatch: |o| (agent_dispatch(o), Lane::Compat);
    "protocore.contracts.runtime_constants.RuntimeConstantsProvider" => ConstantsProvider: |o| (constants_provider(o), Lane::Compat);
    "protocore.contracts.config.ICoreConstantsProvider" => ConstantsProvider: |o| (constants_provider(o), Lane::Compat);
    "protocore.contracts.background.WorkHandle" => protocore::ports::background::WorkHandle: |o| (Arc::new(bg::PyWorkHandle(HostObj::new(o))), Lane::Compat);
}

/// `obj` as the port of `protocol`, with its lane.
pub(crate) fn classify(protocol: &str, obj: &Bound<'_, PyAny>) -> Option<(AnyPort, Lane)> {
    PORTS
        .iter()
        .find(|(p, _)| *p == protocol)
        .map(|(_, make)| make(obj))
}
