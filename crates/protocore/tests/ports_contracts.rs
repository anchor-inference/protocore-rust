// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The port contracts: every trait is usable as `dyn`, the witness reads the
//! ports at the point of the call, a host's exception keeps its class chain
//! and object, a provider stream keeps the kind of its first item.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arc_swap::ArcSwap;
use protocore::contracts::types::{MessageRole, StopReason};
use protocore::ports::background::{BackgroundTaskPool, WorkHandle, WorkPool};
use protocore::ports::contract::{
    self, LLMRequest, LLMResponse, LLMStreamEvent, Message, ProviderDelta,
};
use protocore::ports::drive::{EventStream, PortStream};
use protocore::ports::engine_view::{EngineSlots, EngineView};
use protocore::ports::hooks::{HookManager, LifecycleRegistry};
use protocore::ports::llm::{
    LlmProvider, ProviderChain, ProviderStream, StreamItem, StreamKind, UniformStream,
};
use protocore::ports::mcp::McpTransport;
use protocore::ports::policy::{
    AgentLoop, CacheObserver, ReasoningEffortClassifier, RequestManifestSink, ResilienceClassifier,
    TurnContextProvider, TurnPolicy, TurnState,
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
use protocore::ports::{
    CallCx, CancelEventPort, DriveId, HostValue, NativeDrive, PortError, PortFuture, Ports, Raised,
    TurnScope, native, ready,
};

// Every port can be used as `dyn` (does not compile otherwise).
macro_rules! dyn_compatible {
    ($($port:ident),* $(,)?) => {
        $(const _: Option<&'static dyn $port> = None;)*
    };
}

dyn_compatible!(
    LlmProvider,
    ProviderChain,
    Tool,
    ToolRegistry,
    ToolRetriever,
    ToolSafetyPolicy,
    ToolOutcomeStore,
    DelegationTool,
    ToolTransport,
    HookManager,
    LifecycleRegistry,
    TurnPolicy,
    TurnState,
    AgentLoop,
    ResilienceClassifier,
    CacheObserver,
    RequestManifestSink,
    ReasoningEffortClassifier,
    TurnContextProvider,
    PromptTemplateProvider,
    McpTransport,
    BackgroundTaskPool,
    WorkPool,
    WorkHandle,
    SkillStore,
    BlobStore,
    RunStore,
    RunToolErrorCounter,
    RunRefusedCallCounter,
    SessionStore,
    TodoStorage,
    SearchIndex,
    Memory,
    MemoryWritePolicy,
    MemoryContentScanner,
    Workspace,
    AgentDispatch,
    ConstantsProvider,
    EventStream,
    CancelEventPort,
    EngineView,
);

/// A provider that answers with its name and streams a scripted list.
struct Scripted {
    name: &'static str,
    items: Vec<StreamItem>,
    counted: AtomicUsize,
}

struct ListStream(std::vec::IntoIter<StreamItem>);

impl PortStream<StreamItem> for ListStream {
    fn next<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, Option<StreamItem>> {
        ready(Ok(self.0.next()))
    }

    fn aclose<'a>(&'a mut self, _cx: &CallCx) -> PortFuture<'a, ()> {
        self.0 = Vec::new().into_iter();
        ready(Ok(()))
    }
}

impl LlmProvider for Scripted {
    fn stream_with_tools<'a>(
        &'a self,
        _cx: &CallCx,
        _request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        let items = self.items.clone();
        native(async move { Ok(Box::new(ListStream(items.into_iter())) as ProviderStream) })
    }

    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        _schema: serde_json::Map<String, serde_json::Value>,
    ) -> PortFuture<'a, LLMResponse> {
        self.complete_text(cx, request)
    }

    fn complete_text<'a>(
        &'a self,
        _cx: &CallCx,
        _request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        ready(Ok(LLMResponse {
            message: Message::text_message(MessageRole::Assistant, self.name),
            stop_reason: StopReason::EndTurn,
            usage: Default::default(),
        }))
    }

    fn count_tokens(
        &self,
        _cx: &CallCx,
        text: &str,
        _model: Option<&str>,
    ) -> Result<i64, PortError> {
        self.counted.fetch_add(1, Ordering::SeqCst);
        Ok(i64::try_from(text.len()).unwrap())
    }
}

/// The ports of a test engine: only the provider is real.
fn ports_with(llm: Arc<dyn LlmProvider>) -> Ports {
    Ports::new(
        llm,
        Arc::new(stubs::Registry),
        Arc::new(stubs::Events),
        Arc::new(stubs::Hooks),
        Arc::new(stubs::Skills),
        Arc::new(stubs::Blobs),
    )
}

fn scripted(name: &'static str, items: Vec<StreamItem>) -> Arc<Scripted> {
    Arc::new(Scripted {
        name,
        items,
        counted: AtomicUsize::new(0),
    })
}

fn cx_for(ports: Ports) -> (CallCx, Arc<ArcSwap<Ports>>) {
    let cell = Arc::new(ArcSwap::from_pointee(ports));
    let (drive, _pull) = NativeDrive::open();
    (
        CallCx::new(drive, cell.clone(), DriveId::next(), "run-1", "tenant-1"),
        cell,
    )
}

#[tokio::test]
async fn the_witness_reads_the_port_at_the_point_of_the_call() {
    let first = scripted("first", vec![]);
    let (cx, cell) = cx_for(ports_with(first));
    let answer = cx.ports().llm.complete_text(&cx, request()).await.unwrap();
    assert_eq!(answer.message.text(), "first");
    // `engine.llm = …` in the middle of a turn: the next call sees it.
    let second = scripted("second", vec![]);
    cell.rcu(|p| p.with_llm(second.clone()));
    let answer = cx.ports().llm.complete_text(&cx, request()).await.unwrap();
    assert_eq!(answer.message.text(), "second");
    assert_eq!(cx.ports().llm.count_tokens(&cx, "four", None).unwrap(), 4);
    assert_eq!(second.counted.load(Ordering::SeqCst), 1);
}

#[test]
fn a_fork_is_a_new_branch_of_the_same_drive() {
    let (cx, _) = cx_for(ports_with(scripted("p", vec![])));
    let a = cx.fork();
    let b = cx.fork();
    assert_eq!((cx.branch(), a.branch(), b.branch()), (0, 1, 2));
    assert_eq!(a.drive(), cx.drive());
    assert_eq!((a.run_id(), a.tenant_id()), ("run-1", "tenant-1"));
    a.cancel().request();
    assert_eq!(
        cx.cancel().pending(),
        1,
        "branches share the drive's cancellation"
    );
}

#[test]
fn the_delivery_chosen_at_the_open_is_kept_by_every_branch() {
    use protocore::ports::drive::Delivery;
    let (cx, _) = cx_for(ports_with(scripted("p", vec![])));
    assert_eq!(cx.delivery(), Delivery::Projected);
    let raw = cx.with_delivery(Delivery::Raw);
    assert_eq!(raw.delivery(), Delivery::Raw);
    assert_eq!(raw.fork().delivery(), Delivery::Raw);
    assert_eq!(raw.fork().fork().delivery(), Delivery::Raw);
}

#[tokio::test]
async fn the_turn_scope_tells_code_of_the_drive_from_other_code() {
    let id = DriveId::next();
    assert_eq!(TurnScope::current(), None);
    let inside = TurnScope::run(id, async { TurnScope::current() }).await;
    assert_eq!(inside, Some(id));
    assert_ne!(DriveId::next(), id);
}

fn request() -> LLMRequest {
    LLMRequest::new("model", Vec::new())
}

fn delta(n: i64) -> StreamItem {
    StreamItem::Delta(ProviderDelta::text(n.to_string()))
}

fn event(n: i64) -> StreamItem {
    StreamItem::Event(LLMStreamEvent {
        name: n.to_string(),
        payload: serde_json::Map::new(),
    })
}

#[tokio::test]
async fn the_first_item_decides_the_kind_of_a_provider_stream() {
    let provider = scripted("p", vec![event(1), delta(2), event(3), delta(4)]);
    let (cx, _) = cx_for(ports_with(provider.clone()));
    let stream = provider.stream_with_tools(&cx, request()).await.unwrap();
    let mut uniform = UniformStream::new(stream);
    let mut seen = Vec::new();
    while let Some(item) = uniform.next(&cx).await.unwrap() {
        seen.push(item);
    }
    assert_eq!(seen, vec![event(1), event(3)]);
    assert_eq!(uniform.kind(), Some(StreamKind::Event));
    uniform.aclose(&cx).await.unwrap();
}

#[tokio::test]
async fn an_empty_provider_stream_has_no_kind() {
    let provider = scripted("p", vec![]);
    let (cx, _) = cx_for(ports_with(provider.clone()));
    let mut uniform = UniformStream::new(provider.stream_with_tools(&cx, request()).await.unwrap());
    assert!(uniform.next(&cx).await.unwrap().is_none());
    assert_eq!(uniform.kind(), None);
}

#[test]
fn a_host_exception_keeps_its_classes_message_and_object() {
    let origin = HostValue::new("the exception object");
    let raised = Raised::new(
        [
            "builtins.TimeoutError",
            "builtins.OSError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        "slow",
    )
    .with_origin(origin.clone());
    let err = PortError::Exception(raised);
    assert!(err.is_instance("builtins.OSError"));
    assert!(!err.is_instance("builtins.ValueError"));
    assert_eq!(err.to_string(), "TimeoutError: slow");
    assert!(err.raised().origin().unwrap().ptr_eq(&origin));
    let cancelled = PortError::cancelled();
    assert!(protocore::exec::cancel::IsCancelled::is_cancelled(
        &cancelled
    ));
    assert!(cancelled.is_instance("asyncio.exceptions.CancelledError"));
    assert_eq!(cancelled.to_string(), "CancelledError");
}

#[test]
fn module_state_on_the_engine_starts_empty_and_is_cleared_by_rearm() {
    #[derive(Default)]
    struct SoftStop {
        stage: Option<String>,
    }
    let (mut cx, _) = cx_for(ports_with(scripted("p", vec![])));
    let slots = EngineSlots::new();
    assert_eq!(
        slots.with::<SoftStop, _>(&mut cx, |s| s.stage.clone()),
        None
    );
    slots.with::<SoftStop, _>(&mut cx, |s| s.stage = Some("nudged".into()));
    assert_eq!(
        slots
            .with_unwitnessed::<SoftStop, _>(|s| s.stage.clone())
            .as_deref(),
        Some("nudged")
    );
    slots.clear();
    assert_eq!(
        slots.with::<SoftStop, _>(&mut cx, |s| s.stage.clone()),
        None
    );
}

#[test]
fn every_stand_in_names_the_type_it_stands_for() {
    for (name, from) in contract::STAND_INS {
        assert!(from.starts_with("protocore."), "{name} -> {from}");
        assert!(from.ends_with(&format!(".{name}")), "{name} -> {from}");
    }
    let _ = contract::TokenUsage::default();
}

mod stubs {
    //! Ports the tests above never call.

    use super::*;
    use protocore::ports::contract::*;
    use protocore::ports::tools::{GroupDeclaration, SurfaceArgs, ToolSearchArgs};

    fn unused<T>() -> Result<T, PortError> {
        Err(PortError::exception(
            ["builtins.NotImplementedError"],
            "not used by this test",
        ))
    }

    pub struct Registry;
    impl ToolRegistry for Registry {
        fn register(&self, _: &CallCx, _: Arc<dyn Tool>) -> Result<(), PortError> {
            unused()
        }
        fn unregister(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
            unused()
        }
        fn get(&self, _: &CallCx, _: &str) -> Result<Option<Arc<dyn Tool>>, PortError> {
            Ok(None)
        }
        fn list_all(&self, _: &CallCx) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            Ok(Vec::new())
        }
        fn list_for_tenant(
            &self,
            _: &CallCx,
            _: &str,
            _: &ToolVisibilityPolicy,
        ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            unused()
        }
        fn filter_by_whitelist(
            &self,
            _: &CallCx,
            _: &[String],
        ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            unused()
        }
        fn search(
            &self,
            _: &CallCx,
            _: &str,
            _: ToolSearchArgs<'_>,
        ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            unused()
        }
        fn compute_effective_surface(
            &self,
            _: &CallCx,
            _: &str,
            _: &ToolVisibilityPolicy,
            _: SurfaceArgs<'_>,
        ) -> Result<Vec<ToolDefinition>, PortError> {
            unused()
        }
        fn declare_group(&self, _: &CallCx, _: GroupDeclaration) -> Result<(), PortError> {
            unused()
        }
        fn undeclare_group(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
            unused()
        }
        fn tool_groups(&self, _: &CallCx) -> Result<Vec<ToolGroup>, PortError> {
            unused()
        }
    }

    pub struct Events;
    impl EventStream for Events {
        fn emit<'a>(&'a self, _: &CallCx, _: Event) -> PortFuture<'a, ()> {
            ready(Ok(()))
        }
        fn subscribe(
            &self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> Result<Box<dyn PortStream<Event>>, PortError> {
            unused()
        }
        fn trim<'a>(&'a self, _: &CallCx, _: &str, _: &str, _: i64) -> PortFuture<'a, ()> {
            ready(Ok(()))
        }
    }

    pub struct Hooks;
    impl HookManager for Hooks {
        fn invoke<'a>(
            &'a self,
            _: &CallCx,
            _: HookEvent,
            _: serde_json::Map<String, serde_json::Value>,
            _: &str,
        ) -> PortFuture<'a, HookResult> {
            ready(unused())
        }
        fn register<'a>(&'a self, _: &CallCx, _: HookSpec) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn unregister<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn list<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: Option<HookEvent>,
        ) -> PortFuture<'a, Vec<HookSpec>> {
            ready(Ok(Vec::new()))
        }
    }

    pub struct Skills;
    impl SkillStore for Skills {
        fn list<'a>(&'a self, _: &CallCx, _: &str) -> PortFuture<'a, Vec<SkillIndexEntry>> {
            ready(Ok(Vec::new()))
        }
        fn load<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, SkillBundle> {
            ready(unused())
        }
        fn upsert<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: SkillManifest,
            _: String,
        ) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn create<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: SkillUpsertInput,
        ) -> PortFuture<'a, SkillIndexEntry> {
            ready(unused())
        }
        fn update<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: SkillUpsertInput,
        ) -> PortFuture<'a, SkillIndexEntry> {
            ready(unused())
        }
        fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn set_enabled<'a>(&'a self, _: &CallCx, _: &str, _: &str, _: bool) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn list_subset<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: Vec<String>,
        ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
            ready(unused())
        }
        fn list_enabled_subset<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: Vec<String>,
        ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
            ready(unused())
        }
        fn list_files<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
        ) -> PortFuture<'a, Vec<SkillFileRef>> {
            ready(unused())
        }
        fn load_file<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: &str,
        ) -> PortFuture<'a, Option<Vec<u8>>> {
            ready(unused())
        }
    }

    pub struct Blobs;
    impl BlobStore for Blobs {
        fn put<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: Vec<u8>,
            _: &str,
            _: Option<serde_json::Map<String, serde_json::Value>>,
        ) -> PortFuture<'a, BlobMetadata> {
            ready(unused())
        }
        fn get<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, Vec<u8>> {
            ready(unused())
        }
        fn get_stream(
            &self,
            _: &CallCx,
            _: &str,
            _: &str,
        ) -> Result<Box<dyn PortStream<Vec<u8>>>, PortError> {
            unused()
        }
        fn head<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, BlobMetadata> {
            ready(unused())
        }
        fn exists<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, bool> {
            ready(Ok(false))
        }
        fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, bool> {
            ready(Ok(false))
        }
        fn list_prefix<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: i64,
        ) -> PortFuture<'a, Vec<BlobMetadata>> {
            ready(Ok(Vec::new()))
        }
    }
}

/// `except Exception` takes a host's exception and nothing else: not a
/// cancellation, not another `BaseException`, and not the wheel's
/// `UnbuiltError`, which says a part is missing rather than that the host
/// failed.
#[test]
fn except_exception_swallows_a_host_exception_but_not_unbuilt() {
    let host = PortError::exception(["builtins.KeyError", "builtins.Exception"], "k");
    assert!(!host.is_unbuilt());
    assert!(host.swallow_unless_unbuilt().is_ok());
    let unbuilt = protocore::runtime::query_engine::unbuilt_port_error("stream", "a part");
    assert!(unbuilt.is_unbuilt());
    let unbuilt = unbuilt.swallow_unless_unbuilt().unwrap_err();
    assert!(unbuilt.is_instance(protocore::ports::UNBUILT_ERROR));
    assert!(matches!(
        PortError::cancelled().swallow_unless_unbuilt(),
        Err(PortError::Cancelled(_))
    ));
    let base = PortError::Base(Raised::new(
        ["builtins.KeyboardInterrupt", "builtins.BaseException"],
        "",
    ));
    assert!(base.swallow_unless_unbuilt().is_err());
}
