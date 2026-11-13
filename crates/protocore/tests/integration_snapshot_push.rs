// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A snapshot reads the host's object of the run state in first. What the
//! crate wrote into its handle since the last write-back goes to that
//! object before every snapshot, so the read takes nothing back: the
//! reference has one object and nothing to lose there.

#[path = "integration/harness.rs"]
pub mod harness;

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use harness::{collect, start};
use protocore::contracts::run_state::{ConsecutiveErrorStreak, RunScopedState, RunStateHostSync};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{Message, MessageRole, StopReason, ToolDefinition, ToolResult};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::query_engine::snapshot::EngineSnapshot;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

type Held = (BTreeSet<String>, Option<ConsecutiveErrorStreak>);

/// The host's object of the run state: its own copy of the fields the
/// crate writes, read into the handle by `pull` and written by `push`.
struct HostObject {
    handle: Weak<RunScopedState>,
    held: LevelLock<Held>,
}

impl RunStateHostSync for HostObject {
    fn pull(&self, _: &CallCx) -> Result<(), protocore::ports::PortError> {
        let Some(handle) = self.handle.upgrade() else {
            return Ok(());
        };
        let (satisfied, streak) = self.held.with(|h| h.clone());
        handle.with(|d| {
            d.satisfied_preconditions = satisfied;
            d.consecutive_error = streak;
        });
        Ok(())
    }
    fn push(&self, _: &CallCx) -> Result<(), protocore::ports::PortError> {
        let Some(handle) = self.handle.upgrade() else {
            return Ok(());
        };
        let written = handle.with(|d| {
            (
                d.satisfied_preconditions.clone(),
                d.consecutive_error.clone(),
            )
        });
        self.held.with(|h| *h = written);
        Ok(())
    }
}

fn hosted(engine: &QueryEngine) -> Arc<HostObject> {
    let state = engine.run_state();
    let host = Arc::new(HostObject {
        handle: Arc::downgrade(&state),
        held: LevelLock::new(Level::Cell, (BTreeSet::new(), None)),
    });
    let sync: Arc<dyn RunStateHostSync> = host.clone();
    state.with(|d| d.host_sync = Some(sync));
    host
}

fn engine_with(llm: &InMemoryLLMProvider, rc: LoopConstants) -> (QueryEngine, Arc<ToolRegistry>) {
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let ports = Ports::new(
        Arc::new(llm.clone()),
        registry.clone(),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(InMemoryHookManager::new()),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.tool_rules_mark_key = "bench-key".into();
    config.rc = Arc::new(rc);
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    (engine, registry)
}

#[tokio::test]
async fn a_snapshot_keeps_what_the_crate_wrote_since_the_last_push() {
    let llm = InMemoryLLMProvider::new();
    let (engine, _) = engine_with(&llm, LoopConstants::default());
    let host = hosted(&engine);
    engine.run_state().with(|d| {
        d.satisfied_preconditions.insert("Read:a".into());
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    protocore::runtime::query::persist_snapshot(&engine, &cx)
        .await
        .unwrap();
    let expected: BTreeSet<String> = ["Read:a".to_owned()].into();
    assert_eq!(
        engine
            .run_state()
            .with(|d| d.satisfied_preconditions.clone()),
        expected
    );
    assert_eq!(host.held.with(|h| h.0.clone()), expected);
}

/// A concurrent-safe read that succeeds or fails as asked.
struct Read {
    name: &'static str,
    fails: bool,
}

impl Tool for Read {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.name.to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": self.name,
            "description": "reads a file",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn is_concurrent_safe(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(true)
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        let mut result = ToolResult::new("", if self.fails { "no such file" } else { "text" });
        result.is_error = self.fails;
        ready(Ok(result))
    }
}

#[tokio::test]
async fn the_snapshots_of_a_fanned_out_batch_keep_its_replayed_state() {
    let path = |p: &str| {
        let Value::Object(m) = json!({"path": p}) else {
            unreachable!()
        };
        m
    };
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("a".to_owned(), "Read".to_owned(), path("a")),
            ("b".to_owned(), "Missing".to_owned(), path("b")),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let rc = LoopConstants {
        parallel_read_tools_enabled: true,
        tool_preconditions_enabled: true,
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        ..LoopConstants::default()
    };
    let (engine, registry) = engine_with(&llm, rc);
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    for (name, fails) in [("Read", false), ("Missing", true)] {
        registry
            .register(&cx, Arc::new(Read { name, fails }))
            .unwrap();
    }
    drop(cx);
    let host = hosted(&engine);
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "read")))
        .unwrap();
    let (mut pull, task) = start(&engine, admitted);
    collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let (satisfied, streak) = host.held.with(|h| h.clone());
    assert!(satisfied.contains("Read:a"), "{satisfied:?}");
    let streak = streak.expect("the failed read's streak");
    assert_eq!(streak.tool_name.as_deref(), Some("Missing"));
    assert_eq!(streak.count, 1);
}
