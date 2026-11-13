// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A delegation call through the native serial dispatch: the tree's
//! cumulative ledger is charged for the child runs the call starts, once
//! per call id; a tree that cannot pay refuses the call without invoking
//! the tool; this run's tree permit gives its slot back across the join on
//! the child and takes it again after; and a permit the crate cannot drive
//! is refused loudly rather than read as no permit.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, start};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, StopReason, ToolDefinition, ToolResult,
};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::ToolContext;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::tools::{DelegationTool, Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, HostValue, PortError, PortFuture, Ports, ready};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig, TurnError};
use protocore::runtime::run_work_budget::SharedRunWorkLedger;
use protocore::runtime::subagent_budget::{SharedSubagentTreePermit, SubagentTreeBudget};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// What the tool saw: the tree budget's slots in use while it ran.
type Seen = Arc<LevelLock<Vec<i64>>>;

/// A delegation tool that starts `children` child runs per call and
/// records how many tree slots were in use while it ran.
struct Delegate {
    children: i64,
    background: bool,
    budget: Option<Arc<SubagentTreeBudget>>,
    seen: Seen,
}

struct Contract {
    children: i64,
    background: bool,
}

impl DelegationTool for Contract {
    fn child_run_count(&self, _: &CallCx, _: &Map<String, Value>) -> Result<i64, PortError> {
        Ok(self.children)
    }
    fn is_background_call(&self, _: &CallCx, _: &Map<String, Value>) -> Result<bool, PortError> {
        Ok(self.background)
    }
}

impl Tool for Delegate {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Delegate".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Delegate",
            "description": "delegate work",
            "parameters": {"type": "object", "properties": {}, "required": []},
        }))
        .unwrap())
    }
    fn as_delegation(&self, _: &CallCx) -> Result<Option<Arc<dyn DelegationTool>>, PortError> {
        Ok(Some(Arc::new(Contract {
            children: self.children,
            background: self.background,
        })))
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        let in_use = self.budget.as_ref().map_or(-1, |b| b.in_use());
        self.seen.with(|s| s.push(in_use));
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        ready(Ok(ToolResult::new(call_id, "children done")))
    }
}

fn engine_with(llm: &InMemoryLLMProvider, rc: LoopConstants, tool: Delegate) -> QueryEngine {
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
    config.rc = Arc::new(rc);
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry.register(&cx, Arc::new(tool)).unwrap();
    engine
}

fn rc(max_child_runs: i64) -> LoopConstants {
    LoopConstants {
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        max_subagent_runs_per_tree: max_child_runs,
        ..LoopConstants::default()
    }
}

fn delegate(children: i64, budget: Option<Arc<SubagentTreeBudget>>) -> (Delegate, Seen) {
    let seen: Seen = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    (
        Delegate {
            children,
            background: false,
            budget,
            seen: seen.clone(),
        },
        seen,
    )
}

fn results(engine: &QueryEngine) -> Vec<(String, String, bool)> {
    engine
        .history()
        .iter()
        .flat_map(|m| m.content_blocks.clone())
        .filter_map(|b| match b {
            ContentBlock::ToolResult(r) => Some((r.tool_call_id, r.content, r.is_error)),
            _ => None,
        })
        .collect()
}

fn ledger(engine: &QueryEngine) -> Arc<SharedRunWorkLedger> {
    engine
        .run_state()
        .with(|d| d.run_work_ledger.clone())
        .expect("a ledger on the run state")
        .as_any_arc()
        .and_then(|a| a.downcast::<SharedRunWorkLedger>().ok())
        .expect("the crate's ledger")
}

async fn one_call(engine: &QueryEngine) -> Result<(), TurnError> {
    let admitted = engine
        .admit(Some(Message::text_message(MessageRole::User, "go")))
        .unwrap();
    let (mut pull, task) = start(engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap()
}

fn queue_call(llm: &InMemoryLLMProvider, id: &str) {
    llm.queue_tool_call_response(id, "Delegate", Some(&Map::new()), "", 0);
}

#[tokio::test]
async fn a_serial_delegation_charges_the_child_runs_it_starts() {
    let llm = InMemoryLLMProvider::new();
    queue_call(&llm, "d-1");
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (tool, seen) = delegate(3, None);
    let engine = engine_with(&llm, rc(10), tool);
    one_call(&engine).await.unwrap();

    assert_eq!(seen.with(|s| s.len()), 1);
    assert_eq!(ledger(&engine).child_runs_started(), 3);
    assert_eq!(
        results(&engine),
        vec![("d-1".to_owned(), "children done".to_owned(), false)]
    );
}

#[tokio::test]
async fn an_exhausted_tree_refuses_the_call_without_invoking_the_tool() {
    let llm = InMemoryLLMProvider::new();
    queue_call(&llm, "d-1");
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (tool, seen) = delegate(1, None);
    let engine = engine_with(&llm, rc(2), tool);
    // The tree already started both of its child runs.
    let _ = protocore::runtime::query::dispatch::delegation::resolve_run_work_ledger(&engine)
        .unwrap()
        .reserve_child_runs(2, Some("earlier"));
    one_call(&engine).await.unwrap();

    assert!(seen.with(|s| s.is_empty()));
    let got = results(&engine);
    assert_eq!(got.len(), 1);
    assert!(got[0].2);
    assert!(
        got[0]
            .1
            .starts_with("Delegation budget exhausted (subagent_run_budget_exhausted: "),
        "{}",
        got[0].1
    );
    assert_eq!(ledger(&engine).child_runs_started(), 2);
}

#[tokio::test]
async fn a_call_asking_for_more_than_is_left_is_told_how_many_fit() {
    let llm = InMemoryLLMProvider::new();
    queue_call(&llm, "d-1");
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (tool, seen) = delegate(5, None);
    let engine = engine_with(&llm, rc(3), tool);
    one_call(&engine).await.unwrap();

    assert!(seen.with(|s| s.is_empty()));
    let got = results(&engine);
    assert!(
        got[0]
            .1
            .starts_with("Delegation budget too small for this call"),
        "{}",
        got[0].1
    );
    assert!(got[0].1.contains("the tree can still afford 3"));
    assert_eq!(ledger(&engine).child_runs_started(), 0);
}

#[tokio::test]
async fn the_permit_gives_its_slot_back_across_the_join_and_takes_it_again() {
    let llm = InMemoryLLMProvider::new();
    queue_call(&llm, "d-1");
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let budget = SubagentTreeBudget::shared(1, 0);
    assert_eq!(
        budget.try_acquire(None),
        protocore::runtime::subagent_budget::Attempt::Acquired
    );
    let permit = SharedSubagentTreePermit::shared(budget.clone(), true);
    let (tool, seen) = delegate(1, Some(budget.clone()));
    let engine = engine_with(&llm, rc(10), tool);
    engine.run_state().with(|d| {
        d.subagent_tree_permit = Some(HostValue::new(()));
        d.subagent_tree_permit_native = Some(permit.clone());
    });
    one_call(&engine).await.unwrap();

    // Released while the tool (the child's join) ran, held again after.
    assert_eq!(seen.with(|s| s.clone()), vec![0]);
    assert!(permit.held());
    assert_eq!(budget.in_use(), 1);
}

#[tokio::test]
async fn a_background_delegation_keeps_its_slot() {
    let llm = InMemoryLLMProvider::new();
    queue_call(&llm, "d-1");
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let budget = SubagentTreeBudget::shared(1, 0);
    let _ = budget.try_acquire(None);
    let permit = SharedSubagentTreePermit::shared(budget.clone(), true);
    let (mut tool, seen) = delegate(1, Some(budget.clone()));
    tool.background = true;
    let engine = engine_with(&llm, rc(10), tool);
    engine.run_state().with(|d| {
        d.subagent_tree_permit = Some(HostValue::new(()));
        d.subagent_tree_permit_native = Some(permit.clone());
    });
    one_call(&engine).await.unwrap();

    assert_eq!(seen.with(|s| s.clone()), vec![1]);
    assert!(permit.held());
}

#[tokio::test]
async fn a_permit_the_crate_cannot_drive_is_refused_loudly() {
    let llm = InMemoryLLMProvider::new();
    queue_call(&llm, "d-1");
    let (tool, seen) = delegate(1, None);
    let engine = engine_with(&llm, rc(10), tool);
    // The host set a permit, but not one the crate can release.
    engine
        .run_state()
        .with(|d| d.subagent_tree_permit = Some(HostValue::new(())));
    let err = one_call(&engine).await.unwrap_err();

    assert!(
        matches!(&err, TurnError::Unbuilt { area, what } if *area == "dispatch"
            && what.contains("SubagentTreePermit")),
        "{err:?}"
    );
    assert!(seen.with(|s| s.is_empty()));
}

#[tokio::test]
async fn adjacent_delegations_fan_out_and_each_is_charged() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("d-1".to_owned(), "Delegate".to_owned(), Map::new()),
            ("d-2".to_owned(), "Delegate".to_owned(), Map::new()),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (tool, seen) = delegate(2, None);
    let rc = LoopConstants {
        max_concurrent_subagents: 2,
        max_concurrent_subagents_per_tree: 1,
        ..rc(10)
    };
    let engine = engine_with(&llm, rc, tool);
    one_call(&engine).await.unwrap();

    assert_eq!(seen.with(|s| s.len()), 2);
    assert_eq!(ledger(&engine).child_runs_started(), 4);
    assert_eq!(
        results(&engine),
        vec![
            ("d-1".to_owned(), "children done".to_owned(), false),
            ("d-2".to_owned(), "children done".to_owned(), false),
        ]
    );
    // The tree budget was minted onto the run state, and every slot is back.
    let budget = engine
        .run_state()
        .with(|d| d.subagent_tree_budget.clone())
        .expect("a minted tree budget");
    assert_eq!(budget.capacity(), 1);
    assert_eq!(budget.in_use(), 0);
    assert!(engine.with_state_host(|s| s.open_intents.is_empty()));
}

/// A delegation tool whose child waits until its sibling has started too:
/// it answers "together" when the two overlapped and "alone" otherwise.
struct Rendezvous {
    started: Arc<std::sync::atomic::AtomicUsize>,
}

impl Tool for Rendezvous {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Delegate".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Delegate",
            "description": "delegate work",
            "parameters": {"type": "object", "properties": {}, "required": []},
        }))
        .unwrap())
    }
    fn as_delegation(&self, _: &CallCx) -> Result<Option<Arc<dyn DelegationTool>>, PortError> {
        Ok(Some(Arc::new(Contract {
            children: 1,
            background: false,
        })))
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        use std::sync::atomic::Ordering;
        let started = self.started.clone();
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        protocore::ports::native(async move {
            started.fetch_add(1, Ordering::SeqCst);
            for _ in 0..200 {
                if started.load(Ordering::SeqCst) >= 2 {
                    return Ok(ToolResult::new(call_id, "together"));
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            Ok(ToolResult::new(call_id, "alone"))
        })
    }
}

/// Two adjacent delegation calls are children that run at the same time:
/// the pin fans them out, and running them one after the other is a
/// different turn, not a slower one.
#[tokio::test]
async fn two_delegations_in_one_message_run_at_the_same_time() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("d-1".to_owned(), "Delegate".to_owned(), Map::new()),
            ("d-2".to_owned(), "Delegate".to_owned(), Map::new()),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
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
    config.rc = Arc::new(LoopConstants {
        max_concurrent_subagents: 2,
        ..rc(0)
    });
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    registry
        .register(
            &cx,
            Arc::new(Rendezvous {
                started: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
        )
        .unwrap();
    one_call(&engine).await.unwrap();

    assert_eq!(
        results(&engine),
        vec![
            ("d-1".to_owned(), "together".to_owned(), false),
            ("d-2".to_owned(), "together".to_owned(), false),
        ]
    );
}

/// A snapshot that fails once the batch's intents are recorded.
struct FailsOnReservedIntents;

impl protocore::runtime::query_engine::SnapshotSource for FailsOnReservedIntents {
    fn snapshot(&self, engine: &QueryEngine) -> Result<Value, TurnError> {
        if engine.with_state_host(|s| !s.open_intents.is_empty()) {
            return Err(TurnError::Internal("the snapshot store is down".into()));
        }
        Ok(json!({}))
    }
}

/// `_record_batch_tool_intents` stands outside the `try` whose `finally`
/// takes the slot again: when writing the batch's intents fails, the run's
/// permit stays released.
#[tokio::test]
async fn a_failed_write_of_the_batch_intents_leaves_the_slot_released() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("d-1".to_owned(), "Delegate".to_owned(), Map::new()),
            ("d-2".to_owned(), "Delegate".to_owned(), Map::new()),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let budget = SubagentTreeBudget::shared(1, 0);
    assert_eq!(
        budget.try_acquire(None),
        protocore::runtime::subagent_budget::Attempt::Acquired
    );
    let permit = SharedSubagentTreePermit::shared(budget.clone(), true);
    let (tool, seen) = delegate(1, None);
    let rc = LoopConstants {
        max_concurrent_subagents: 2,
        ..rc(10)
    };
    let engine = engine_with(&llm, rc, tool);
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(FailsOnReservedIntents)),
        ..EngineSeams::default()
    });
    engine.run_state().with(|d| {
        d.subagent_tree_permit = Some(HostValue::new(()));
        d.subagent_tree_permit_native = Some(permit.clone());
        d.subagent_tree_budget = Some(budget.clone());
    });
    let err = one_call(&engine)
        .await
        .expect_err("the intents' snapshot fails");
    assert!(err.to_string().contains("snapshot store is down"), "{err}");
    assert!(seen.with(|s| s.is_empty()), "no child ran");
    assert!(!permit.held());
    assert_eq!(budget.in_use(), 0);
}
