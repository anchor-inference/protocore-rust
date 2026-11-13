// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The native tool round of a turn: a call runs once and its result goes
//! back to the model, a misspelt name is answered with the nearest admitted
//! ones, calls past the per-message cap are answered without running, and a
//! fanned-out batch runs and lands in the order the model asked.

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
use protocore::ports::tools::{Tool, ToolRegistry as ToolRegistryPort};
use protocore::ports::{CallCx, PortError, PortFuture, Ports, ready};
use protocore::runtime::events::types::EventType;
use protocore::runtime::query_engine::{EngineSeams, QueryEngine, QueryEngineConfig};
use protocore::runtime::tool_registry::{LexiconChoice, ToolRegistry};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager, InMemoryLLMProvider,
};
use serde_json::{Map, Value, json};

/// A tool that answers with its arguments and remembers every call.
struct Echo {
    name: &'static str,
    concurrent: bool,
    calls: Arc<LevelLock<Vec<Map<String, Value>>>>,
}

impl Tool for Echo {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.name.to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": self.name,
            "description": format!("{} tool", self.name),
            "parameters": {"type": "object", "properties": {"v": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn is_concurrent_safe(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.concurrent)
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        context: ToolContext,
        arguments: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        self.calls.with(|c| c.push(arguments.clone()));
        let call_id = context
            .metadata
            .get("tool_call_id")
            .and_then(|v| v.as_json())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        ready(Ok(ToolResult::new(
            call_id,
            format!("echo {}", Value::Object(arguments)),
        )))
    }
}

type Calls = Arc<LevelLock<Vec<Map<String, Value>>>>;

fn engine_with(
    llm: &InMemoryLLMProvider,
    rc: LoopConstants,
    concurrent: bool,
) -> (QueryEngine, Calls) {
    engine_with_hooks(llm, rc, concurrent, InMemoryHookManager::new())
}

fn engine_with_hooks(
    llm: &InMemoryLLMProvider,
    rc: LoopConstants,
    concurrent: bool,
    hooks: InMemoryHookManager,
) -> (QueryEngine, Calls) {
    let registry = Arc::new(ToolRegistry::new(LexiconChoice::Off, None));
    let ports = Ports::new(
        Arc::new(llm.clone()),
        registry.clone(),
        Arc::new(InMemoryEventStream::new()),
        Arc::new(hooks),
        Arc::new(harness::NoSkills),
        Arc::new(InMemoryBlobStore::new()),
    );
    let mut config = QueryEngineConfig::new("r", "t", "s", "m");
    config.tool_rules_mark_key = "bench-key".into();
    config.rc = Arc::new(rc);
    let engine = QueryEngine::new(config, ports).unwrap();
    engine.set_seams(EngineSeams {
        snapshot: Some(Arc::new(harness::CountingSnapshot::default())),
        ..EngineSeams::default()
    });
    let calls: Calls = Arc::new(LevelLock::new(Level::Cell, Vec::new()));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    for name in ["Lookup", "Probe"] {
        registry
            .register(
                &cx,
                Arc::new(Echo {
                    name,
                    concurrent,
                    calls: calls.clone(),
                }),
            )
            .unwrap();
    }
    (engine, calls)
}

/// The constants of a run whose model-facing history is the history as it
/// stands (no stale trim, no split, no image window).
fn plain_rc() -> LoopConstants {
    LoopConstants {
        tool_result_stale_trim_enabled: false,
        tool_result_split_enabled: false,
        tool_result_image_keep: None,
        ..LoopConstants::default()
    }
}

fn hello() -> Message {
    Message::text_message(MessageRole::User, "hello")
}

fn args(v: &str) -> Map<String, Value> {
    let Value::Object(m) = json!({"v": v}) else {
        unreachable!()
    };
    m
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

#[tokio::test]
async fn a_call_runs_once_and_its_result_goes_back_to_the_model() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response("call-1", "Lookup", Some(&args("x")), "", 0);
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (engine, calls) = engine_with(&llm, plain_rc(), false);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert_eq!(calls.with(|c| c.clone()), vec![args("x")]);
    assert_eq!(
        results(&engine),
        vec![("call-1".to_owned(), "echo {\"v\":\"x\"}".to_owned(), false)]
    );
    let result = events
        .iter()
        .find(|e| e.kind == EventType::ToolResult)
        .expect("a tool_result event");
    assert_eq!(result.payload["success"], json!(true));
    assert_eq!(
        result.payload["content_blocks"],
        json!([{"type": "text", "text": "echo {\"v\":\"x\"}"}])
    );
    let stops: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == EventType::MessageStop)
        .map(|e| &e.payload["stop_reason"])
        .collect();
    assert_eq!(stops, [&json!("tool_use"), &json!("end_turn")]);
    assert_eq!(llm.call_count(), 2);
    // The intent of the call is settled and forgotten.
    assert!(engine.with_state_host(|s| s.open_intents.is_empty()));
}

#[tokio::test]
async fn a_misspelt_name_is_answered_with_the_nearest_admitted_ones() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response("call-1", "Lokup", Some(&args("x")), "", 0);
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let (engine, calls) = engine_with(&llm, plain_rc(), false);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert!(calls.with(|c| c.is_empty()));
    assert_eq!(
        results(&engine),
        vec![(
            "call-1".to_owned(),
            "unknown tool: 'Lokup'. Did you mean: Lookup?".to_owned(),
            true
        )]
    );
}

#[tokio::test]
async fn calls_past_the_per_message_cap_are_answered_but_not_run() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("a".to_owned(), "Lookup".to_owned(), args("1")),
            ("b".to_owned(), "Probe".to_owned(), args("2")),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let rc = LoopConstants {
        max_tool_calls_per_turn: 1,
        ..plain_rc()
    };
    let (engine, calls) = engine_with(&llm, rc, false);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap().unwrap();

    assert_eq!(calls.with(|c| c.clone()), vec![args("1")]);
    let got = results(&engine);
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].0, "b");
    assert!(
        got[1]
            .1
            .starts_with("Not run: one message may make at most 1 tool calls")
    );
    assert!(got[1].2);
}

#[tokio::test]
async fn a_fanned_out_batch_runs_and_lands_in_the_order_asked() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("a".to_owned(), "Lookup".to_owned(), args("1")),
            ("b".to_owned(), "Probe".to_owned(), args("2")),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let rc = LoopConstants {
        parallel_read_tools_enabled: true,
        ..plain_rc()
    };
    let (engine, calls) = engine_with(&llm, rc, true);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    assert_eq!(calls.with(|c| c.len()), 2);
    let got = results(&engine);
    assert_eq!(
        got.iter().map(|r| (r.0.as_str(), r.2)).collect::<Vec<_>>(),
        [("a", false), ("b", false)]
    );
    let announced: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == EventType::ToolResult)
        .map(|e| &e.payload["tool_call_id"])
        .collect();
    assert_eq!(announced, [&json!("a"), &json!("b")]);
    assert!(engine.with_state_host(|s| s.open_intents.is_empty()));
}

#[tokio::test]
async fn an_orphaned_call_is_paired_after_its_message_on_a_teardown() {
    use protocore::contracts::types::ToolUseBlock;
    let llm = InMemoryLLMProvider::new();
    let (engine, _calls) = engine_with(&llm, plain_rc(), false);
    let call = |id: &str| {
        ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.to_owned(),
            name: "Lookup".into(),
            arguments_json: "{}".into(),
        })
    };
    engine.set_history(
        vec![
            hello(),
            Message::new(MessageRole::Assistant, vec![call("a"), call("b")]),
            Message::text_message(MessageRole::User, "later"),
        ]
        .into_iter()
        .collect(),
    );
    protocore::runtime::query::helpers::synthesize_missing_tool_results(&engine).unwrap();
    let history = engine.history();
    let roles: Vec<MessageRole> = history.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::Tool,
            MessageRole::Tool,
            MessageRole::User
        ]
    );
    let got = results(&engine);
    assert_eq!(
        got.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(got.iter().all(|r| r.2 && !r.1.is_empty()));
    // Idempotent: a second teardown pairs nothing more.
    protocore::runtime::query::helpers::synthesize_missing_tool_results(&engine).unwrap();
    assert_eq!(engine.history().len(), 5);
}

/// A pre-tool hook that asks for approval: a plain dispatch parks the call,
/// a preapproved one runs it and lands its result.
#[tokio::test]
async fn a_preapproved_dispatch_runs_a_call_the_gate_would_hold() {
    use protocore::contracts::hooks::{HookAction, HookResult};
    use protocore::contracts::types::{HookEvent, ToolCall};
    use protocore::runtime::query::dispatch::{
        DispatchToolOptions, RoundSink, dispatch_tool_preapproved, dispatch_tool_with,
    };
    use protocore::runtime::turn_policies::VecSink;

    let approval = || {
        let Value::Object(modifications) =
            json!({"requires_approval": true, "approval_token": "tok-1"})
        else {
            unreachable!()
        };
        HookResult {
            action: HookAction::Allow,
            reason: "awaiting user".into(),
            modifications,
            raw_results: Vec::new(),
        }
    };
    let rc = || LoopConstants {
        approval_gate_web_enabled: true,
        ..plain_rc()
    };

    let llm = InMemoryLLMProvider::new();
    let hooks = InMemoryHookManager::new();
    hooks.queue_action(HookEvent::PreToolUse, approval());
    let (held, held_calls) = engine_with_hooks(&llm, rc(), false, hooks);
    let (drive, _pull) = NativeDrive::open();
    let cx = held.call_cx(drive, DriveId::next());
    let call = ToolCall::new("Lookup", args("x"));
    dispatch_tool_with(
        &held,
        &cx,
        &call,
        &mut RoundSink::forwarding(&mut VecSink::default()),
        DispatchToolOptions::default(),
    )
    .await
    .unwrap();
    assert!(
        held_calls.with(|c| c.is_empty()),
        "the gate holds the plain dispatch"
    );
    assert!(results(&held).is_empty());

    let llm = InMemoryLLMProvider::new();
    let hooks = InMemoryHookManager::new();
    hooks.queue_action(HookEvent::PreToolUse, approval());
    let (engine, calls) = engine_with_hooks(&llm, rc(), false, hooks);
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    dispatch_tool_preapproved(
        &engine,
        &cx,
        &call,
        &mut RoundSink::forwarding(&mut VecSink::default()),
    )
    .await
    .unwrap();
    assert_eq!(calls.with(|c| c.clone()), vec![args("x")]);
    let got = results(&engine);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, call.id);
    assert!(!got[0].2);
}

/// A concurrent-safe tool that sleeps, notes that it woke, then raises a
/// `BaseException` the dispatcher does not answer for.
struct Raising {
    name: &'static str,
    delay: std::time::Duration,
    woke: Arc<std::sync::atomic::AtomicBool>,
}

impl Tool for Raising {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.name.to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": self.name,
            "description": format!("{} tool", self.name),
            "parameters": {"type": "object", "properties": {}, "required": []},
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
        let delay = self.delay;
        let woke = self.woke.clone();
        let name = self.name;
        protocore::ports::native(async move {
            tokio::time::sleep(delay).await;
            woke.store(true, std::sync::atomic::Ordering::SeqCst);
            Err(PortError::Base(protocore::ports::Raised::new(
                ["builtins.KeyboardInterrupt"],
                format!("{name} raised"),
            )))
        })
    }
}

/// `asyncio.gather(..., return_exceptions=False)` over a read batch: the
/// branch that fails first in time is the batch's failure, at once, though
/// an earlier call of the message fails later; that call is neither
/// cancelled nor waited for and runs on to its end.
#[tokio::test]
async fn a_read_batch_fails_with_the_first_failure_in_time() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("a".to_owned(), "Slow".to_owned(), Map::new()),
            ("b".to_owned(), "Fast".to_owned(), Map::new()),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let rc = LoopConstants {
        parallel_read_tools_enabled: true,
        ..plain_rc()
    };
    let (engine, _calls) = engine_with(&llm, rc, true);
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    let slow_woke = Arc::new(AtomicBool::new(false));
    let fast_woke = Arc::new(AtomicBool::new(false));
    for (name, delay, woke) in [
        ("Slow", Duration::from_millis(600), slow_woke.clone()),
        ("Fast", Duration::from_millis(20), fast_woke.clone()),
    ] {
        engine
            .ports()
            .tools
            .register(&cx, Arc::new(Raising { name, delay, woke }))
            .unwrap();
    }
    let admitted = engine.admit(Some(hello())).unwrap();
    let started = Instant::now();
    let (mut pull, task) = start(&engine, admitted);
    // The stream stays open while a call left running holds the drive.
    let events = tokio::spawn(async move { collect(&mut pull).await });
    let err = task.await.unwrap().expect_err("the batch fails");
    let elapsed = started.elapsed();
    assert!(
        err.to_string().contains("Fast raised"),
        "the failure first in time, not first in position: {err}"
    );
    assert!(
        elapsed < Duration::from_millis(500),
        "the batch does not wait for the slow call: {elapsed:?}"
    );
    assert!(fast_woke.load(Ordering::SeqCst));
    assert!(!slow_woke.load(Ordering::SeqCst));
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(
        slow_woke.load(Ordering::SeqCst),
        "the slow call runs on to its end, not cancelled"
    );
    events.await.unwrap();
}

/// A drive of a host that keeps the work handed to it, as the binding's
/// does, and counts it.
struct HostLike {
    drive: Arc<NativeDrive>,
    kept: Arc<std::sync::atomic::AtomicUsize>,
}

impl protocore::ports::DriveScope for HostLike {
    fn emit(
        &self,
        ev: protocore::runtime::events::envelope::TurnEvent,
    ) -> futures::future::BoxFuture<'_, Result<(), protocore::exec::emitter::Closed>> {
        self.drive.emit(ev)
    }
    fn cancel(&self) -> &protocore::exec::cancel::CancelSignal {
        self.drive.cancel()
    }
    fn host(&self) -> Option<&(dyn std::any::Any + Send + Sync)> {
        Some(&())
    }
    fn detach(&self, work: futures::future::BoxFuture<'static, ()>) {
        self.kept.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        drop(tokio::spawn(work));
    }
}

/// On a host's drive the calls a failed read batch leaves running are the
/// drive's to keep: the batch fails with the first failure, as on a native
/// drive, and the call still running goes on to its end there.
#[tokio::test]
async fn a_read_batch_failing_on_a_host_drive_hands_the_calls_left_running_to_it() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("a".to_owned(), "Slow".to_owned(), Map::new()),
            ("b".to_owned(), "Fast".to_owned(), Map::new()),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let rc = LoopConstants {
        parallel_read_tools_enabled: true,
        ..plain_rc()
    };
    let (engine, _calls) = engine_with(&llm, rc, true);
    let (drive, mut pull) = NativeDrive::open();
    let cx = engine.call_cx(drive.clone(), DriveId::next());
    let slow_woke = Arc::new(AtomicBool::new(false));
    for (name, delay, woke) in [
        ("Slow", Duration::from_millis(400), slow_woke.clone()),
        (
            "Fast",
            Duration::from_millis(20),
            Arc::new(AtomicBool::new(false)),
        ),
    ] {
        engine
            .ports()
            .tools
            .register(&cx, Arc::new(Raising { name, delay, woke }))
            .unwrap();
    }
    drop(cx);
    let admitted = engine.admit(Some(hello())).unwrap();
    let kept = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(HostLike {
        drive,
        kept: kept.clone(),
    });
    let cx = engine.call_cx(host, DriveId::next());
    let task = tokio::spawn(engine.drive(cx, admitted));
    let events = tokio::spawn(async move { collect(&mut pull).await });
    let err = task.await.unwrap().expect_err("the batch fails");
    assert!(err.to_string().contains("Fast raised"), "{err}");
    assert_eq!(
        kept.load(Ordering::SeqCst),
        1,
        "the slow call was handed over"
    );
    assert!(!slow_woke.load(Ordering::SeqCst));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        slow_woke.load(Ordering::SeqCst),
        "the slow call runs on to its end, not cancelled"
    );
    events.await.unwrap();
}

/// A tool whose concurrency flag cannot be read.
struct Unreadable;

impl Tool for Unreadable {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Unreadable".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Unreadable",
            "description": "a tool",
            "parameters": {"type": "object", "properties": {}, "required": []},
        }))
        .unwrap())
    }
    fn is_concurrent_safe(&self, _: &CallCx) -> Result<bool, PortError> {
        Err(PortError::exception(
            ["builtins.RuntimeError", "builtins.Exception"],
            "the concurrency flag is unreadable",
        ))
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        ready(Ok(ToolResult::new("", "ran")))
    }
}

/// `_is_parallel_safe_tool` is asked of every call of the message, the ones
/// past the per-message cap included, and only then masked: a tool whose
/// flag cannot be read fails the turn though its call would not have run.
#[tokio::test]
async fn the_parallel_check_is_asked_of_a_call_past_the_cap_too() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_multi_tool_call_response(
        &[
            ("a".to_owned(), "Lookup".to_owned(), args("1")),
            ("b".to_owned(), "Unreadable".to_owned(), Map::new()),
        ],
        "",
    );
    llm.queue_response("done", StopReason::EndTurn, 1, 1);
    let rc = LoopConstants {
        max_tool_calls_per_turn: 1,
        parallel_read_tools_enabled: true,
        ..plain_rc()
    };
    let (engine, calls) = engine_with(&llm, rc, true);
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    engine
        .ports()
        .tools
        .register(&cx, Arc::new(Unreadable))
        .unwrap();
    drop(cx);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let _ = collect(&mut pull).await;
    let err = task
        .await
        .unwrap()
        .expect_err("the flag's error is the turn's");
    assert!(err.to_string().contains("unreadable"), "{err}");
    assert!(calls.with(|c| c.is_empty()));
}

/// A tool of the `sandbox` side-effect class: the shell safety policy, with
/// no command spelling declared, sends every call of it for approval.
struct Sandbox;

impl Tool for Sandbox {
    fn name(&self, _: &CallCx) -> Result<String, PortError> {
        Ok("Sandbox".to_owned())
    }
    fn definition(&self, _: &CallCx) -> Result<ToolDefinition, PortError> {
        Ok(serde_json::from_value(json!({
            "name": "Sandbox",
            "description": "runs a command",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}, "required": []},
        }))
        .unwrap())
    }
    fn side_effect_class(&self, _: &CallCx) -> Result<Option<String>, PortError> {
        Ok(Some("sandbox".to_owned()))
    }
    fn invoke<'a>(
        &'a self,
        _: &CallCx,
        _: ToolContext,
        _: Map<String, Value>,
    ) -> PortFuture<'a, ToolResult> {
        ready(Ok(ToolResult::new("", "ran")))
    }
}

struct FixedClock;

impl protocore::exec::clock::Clock for FixedClock {
    fn monotonic(&self) -> f64 {
        1000.25
    }
    fn time(&self) -> f64 {
        1767323045.5
    }
}

/// `created = int(time.time() * 1000)` of `mark_pending_approval`: a wait
/// parked by the dispatch is stamped on the engine's clock.
#[tokio::test]
async fn a_parked_wait_is_stamped_on_the_engines_clock() {
    let llm = InMemoryLLMProvider::new();
    llm.queue_tool_call_response("call-1", "Sandbox", Some(&args("x")), "", 0);
    let (engine, _calls) = engine_with(&llm, plain_rc(), false);
    engine.set_clock(Box::new(FixedClock));
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    engine
        .ports()
        .tools
        .register(&cx, Arc::new(Sandbox))
        .unwrap();
    drop(cx);
    let admitted = engine.admit(Some(hello())).unwrap();
    let (mut pull, task) = start(&engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    let waits = engine.pending_interrupts();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].created_at_ms, 1_767_323_045_500);
}
