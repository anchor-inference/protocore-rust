// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_maybe_seal_longfile_at_voluntary_finish` asks the registry for the
//! sealing tool only once every gate before it let the seal through: a run
//! that owes no seal finishes without the lookup.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness::{collect, start};
use protocore::contracts::tool_registry::{ToolGroup, ToolVisibilityPolicy};
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{Message, MessageRole, StopReason, ToolDefinition};
use protocore::ports::tools::{
    GroupDeclaration, SurfaceArgs, Tool, ToolRegistry as ToolRegistryPort, ToolSearchArgs,
};
use protocore::ports::{CallCx, PortError, Ports};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};

/// The in-memory registry, counting the lookups of one name.
struct Counting {
    inner: ToolRegistry,
    name: &'static str,
    lookups: AtomicUsize,
}

impl ToolRegistryPort for Counting {
    fn register(&self, cx: &CallCx, tool: Arc<dyn Tool>) -> Result<(), PortError> {
        self.inner.register(cx, tool)
    }
    fn unregister(&self, cx: &CallCx, name: &str) -> Result<(), PortError> {
        self.inner.unregister(cx, name)
    }
    fn get(&self, cx: &CallCx, name: &str) -> Result<Option<Arc<dyn Tool>>, PortError> {
        if name == self.name {
            self.lookups.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.get(cx, name)
    }
    fn list_all(&self, cx: &CallCx) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.inner.list_all(cx)
    }
    fn list_for_tenant(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.inner.list_for_tenant(cx, tenant_id, policy)
    }
    fn filter_by_whitelist(
        &self,
        cx: &CallCx,
        names: &[String],
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.inner.filter_by_whitelist(cx, names)
    }
    fn search(
        &self,
        cx: &CallCx,
        query: &str,
        args: ToolSearchArgs<'_>,
    ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
        self.inner.search(cx, query, args)
    }
    fn compute_effective_surface(
        &self,
        cx: &CallCx,
        tenant_id: &str,
        policy: &ToolVisibilityPolicy,
        args: SurfaceArgs<'_>,
    ) -> Result<Vec<ToolDefinition>, PortError> {
        self.inner
            .compute_effective_surface(cx, tenant_id, policy, args)
    }
    fn declare_group(&self, cx: &CallCx, group: GroupDeclaration) -> Result<(), PortError> {
        self.inner.declare_group(cx, group)
    }
    fn undeclare_group(&self, cx: &CallCx, name: &str) -> Result<(), PortError> {
        self.inner.undeclare_group(cx, name)
    }
    fn tool_groups(&self, cx: &CallCx) -> Result<Vec<ToolGroup>, PortError> {
        self.inner.tool_groups(cx)
    }
}

#[tokio::test]
async fn a_finish_that_owes_no_seal_does_not_look_the_sealing_tool_up() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let registry = Arc::new(Counting {
        inner: ToolRegistry::new(LexiconChoice::Off, None),
        name: "FinalizeFile",
        lookups: AtomicUsize::new(0),
    });
    let ports = Ports::new(
        Arc::new(llm.clone()),
        registry.clone(),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.tool_roles = ToolRoleMap::declare(
        [("FinalizeFile".to_owned(), vec![ToolRole::FinalizesPath])],
        [(ToolArgumentSlot::Path, vec!["path".to_owned()])],
    );
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(registry.lookups.load(Ordering::SeqCst), 0);
}
