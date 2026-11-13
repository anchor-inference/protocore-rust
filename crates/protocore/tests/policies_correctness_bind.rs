// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `runtime/correctness_bind.py` at the pin, on a fake engine and a fake
//! lifecycle registry.

#[path = "policies/support.rs"]
pub mod support;

use std::sync::Arc;

use protocore::contracts::middleware::{
    LifecycleContext, LifecycleFailure, LifecycleOutcome, LifecycleRegistration, LifecycleScope,
    LifecycleVerdict, RegistrationKind,
};
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::HookEvent;
use protocore::ports::hooks::{AroundNext, Disposer, Handler, LifecycleRegistry, RegisterArgs};
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::correctness_bind::{
    CommitUsage, CorrectnessHost, IntentView, LifecycleIdentity, commit_usage, fire_lifecycle,
    fire_lifecycle_through, lifecycle_registry, mark_intent_recovery, persist_correctness,
};
use protocore::runtime::events::types::EventType;
use protocore::runtime::telemetry::Span;
use protocore::runtime::usage_ledger::UsageRow;
use serde_json::{Map, Value, json};
use support::{Shared, cx_with, memory_blobs};

struct Engine {
    rc: Arc<LoopConstants>,
    rows: Arc<Shared<Vec<UsageRow>>>,
    spans: Arc<Shared<Vec<Span>>>,
    persisted: Arc<Shared<u32>>,
    persist_fails: bool,
    registry: Option<Arc<dyn LifecycleRegistry>>,
}

impl Engine {
    fn new(rc: LoopConstants) -> Self {
        Self {
            rc: Arc::new(rc),
            rows: Arc::default(),
            spans: Arc::default(),
            persisted: Arc::default(),
            persist_fails: false,
            registry: None,
        }
    }
}

impl CorrectnessHost for Engine {
    fn rc(&self) -> Arc<LoopConstants> {
        self.rc.clone()
    }
    fn run_id(&self) -> String {
        "run-7".to_owned()
    }
    fn session_id(&self) -> String {
        "sess".to_owned()
    }
    fn tenant_id(&self) -> String {
        "ten".to_owned()
    }
    fn usage_rows(&self) -> Vec<UsageRow> {
        self.rows.with(|rows| rows.clone())
    }
    fn set_usage_rows(&self, rows: Vec<UsageRow>) {
        self.rows.with(|slot| *slot = rows);
    }
    fn persist_correctness(&self) -> Result<(), PortError> {
        self.persisted.with(|n| *n += 1);
        if self.persist_fails {
            return Err(PortError::exception(["builtins.OSError"], "disk"));
        }
        Ok(())
    }
    fn lifecycle_hooks(&self) -> Option<Arc<dyn LifecycleRegistry>> {
        self.registry.clone()
    }
    fn push_span(&self, span: Span) {
        self.spans.with(|spans| spans.push(span));
    }
}

/// A registry with `listeners` handlers on every coordinate, answering `outcome`.
struct Registry {
    listeners: usize,
    outcome: LifecycleOutcome,
    seen: Arc<Shared<Vec<LifecycleContext>>>,
}

impl LifecycleRegistry for Registry {
    fn register(
        &self,
        _: &CallCx,
        _: HookEvent,
        _: RegistrationKind,
        _: Handler,
        _: RegisterArgs,
    ) -> Result<Arc<dyn Disposer>, PortError> {
        unimplemented!("the functions under test never register")
    }

    fn registrations(
        &self,
        _: &CallCx,
        point: Option<&HookEvent>,
    ) -> Result<Vec<LifecycleRegistration>, PortError> {
        let handler: Handler = Handler::Lifecycle(Arc::new(|_| {
            Box::pin(std::future::ready(Ok(protocore::ports::HostValue::new(()))))
        }));
        Ok((0..self.listeners)
            .map(|seq| LifecycleRegistration {
                point: *point.expect("the point is asked for"),
                kind: RegistrationKind::Observe,
                owner: "o".to_owned(),
                handler: handler.clone(),
                scope: LifecycleScope::default(),
                priority: 0,
                timeout_s: None,
                seq: seq as i64,
            })
            .collect())
    }

    fn dispatch<'a>(
        &'a self,
        _: &CallCx,
        context: LifecycleContext,
    ) -> PortFuture<'a, LifecycleOutcome> {
        self.seen.with(|seen| seen.push(context));
        ready(Ok(self.outcome.clone()))
    }

    fn around<'a>(
        &'a self,
        _: &CallCx,
        _: LifecycleContext,
        _: AroundNext,
    ) -> PortFuture<'a, LifecycleOutcome> {
        unimplemented!("the functions under test never wrap")
    }
}

fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

fn cx() -> (CallCx, Box<dyn std::any::Any>) {
    cx_with(
        Arc::new(protocore::tests_support::adapters::InMemoryLLMProvider::new()),
        memory_blobs(),
    )
}

fn ledger_on() -> LoopConstants {
    LoopConstants {
        usage_ledger_enabled: true,
        ..LoopConstants::default()
    }
}

fn usage(kind: &str, success: bool) -> CommitUsage {
    CommitUsage {
        kind: kind.to_owned(),
        input_tokens: 3,
        output_tokens: 4,
        success,
        operation_id: Some("op-1".to_owned()),
    }
}

#[test]
fn commit_usage_does_nothing_while_the_ledger_is_off() {
    let engine = Engine::new(LoopConstants::default());
    assert_eq!(commit_usage(&engine, usage("llm", true)).unwrap(), None);
    assert!(engine.usage_rows().is_empty());
    assert_eq!(engine.persisted.with(|n| *n), 0);
}

#[test]
fn commit_usage_appends_persists_and_reports_the_row() {
    let engine = Engine::new(ledger_on());
    let event = commit_usage(&engine, usage("llm", true)).unwrap().unwrap();
    assert_eq!(event.kind, EventType::UsageCommitted);
    assert_eq!(event.run_id, "run-7");
    assert_eq!(
        Value::Object(event.payload),
        json!({"seq": 1, "kind": "llm", "run_id": "run-7", "operation_id": "op-1",
               "input_tokens": 3, "output_tokens": 4, "success": true})
    );
    assert_eq!(engine.usage_rows().len(), 1);
    assert_eq!(engine.persisted.with(|n| *n), 1);
    let second = commit_usage(&engine, usage("tool", false))
        .unwrap()
        .unwrap();
    assert_eq!(second.payload["seq"], json!(2));
    assert_eq!(second.payload["success"], json!(false));
}

#[test]
fn commit_usage_keeps_the_row_when_persisting_fails() {
    let mut engine = Engine::new(ledger_on());
    engine.persist_fails = true;
    let error = commit_usage(&engine, usage("llm", true)).unwrap_err();
    assert!(error.is_instance("builtins.OSError"));
    // The ledger was assigned before the writer ran.
    assert_eq!(engine.usage_rows().len(), 1);
}

#[test]
fn persist_correctness_calls_the_writer() {
    let engine = Engine::new(LoopConstants::default());
    persist_correctness(&engine).unwrap();
    assert_eq!(engine.persisted.with(|n| *n), 1);
}

#[test]
fn the_registry_is_none_without_one_or_with_the_seam_off() {
    let mut engine = Engine::new(LoopConstants::default());
    assert!(lifecycle_registry(&engine).is_none());
    engine.registry = Some(Arc::new(Registry {
        listeners: 1,
        outcome: LifecycleOutcome::default(),
        seen: Arc::default(),
    }));
    assert!(lifecycle_registry(&engine).is_none());
    engine.rc = Arc::new(LoopConstants {
        typed_hooks_enabled: true,
        ..LoopConstants::default()
    });
    assert!(lifecycle_registry(&engine).is_some());
}

fn hooks_on(
    listeners: usize,
    outcome: LifecycleOutcome,
) -> (Engine, Arc<Shared<Vec<LifecycleContext>>>) {
    let mut engine = Engine::new(LoopConstants {
        typed_hooks_enabled: true,
        ..LoopConstants::default()
    });
    let seen: Arc<Shared<Vec<LifecycleContext>>> = Arc::default();
    engine.registry = Some(Arc::new(Registry {
        listeners,
        outcome,
        seen: seen.clone(),
    }));
    (engine, seen)
}

fn payload() -> Map<String, Value> {
    json!({"tool": "Bash"}).as_object().unwrap().clone()
}

#[test]
fn fire_without_a_live_seam_allows_with_the_payload_and_no_event() {
    let (cx, _g) = cx();
    let engine = Engine::new(LoopConstants::default());
    let (outcome, event) = run(fire_lifecycle(
        &cx,
        &engine,
        HookEvent::PreToolUse,
        &payload(),
    ))
    .unwrap();
    assert_eq!(outcome.verdict, LifecycleVerdict::Allow);
    assert_eq!(outcome.payload, payload());
    assert!(event.is_none());
}

#[test]
fn fire_with_nobody_registered_allows_and_dispatches_nothing() {
    let (cx, _g) = cx();
    let (engine, seen) = hooks_on(0, LifecycleOutcome::default());
    let (outcome, event) = run(fire_lifecycle(
        &cx,
        &engine,
        HookEvent::PreToolUse,
        &payload(),
    ))
    .unwrap();
    assert_eq!(outcome.verdict, LifecycleVerdict::Allow);
    assert_eq!(outcome.payload, payload());
    assert!(event.is_none());
    assert!(seen.with(|s| s.is_empty()));
}

#[test]
fn fire_dispatches_the_context_and_reports_an_allow_without_a_reason() {
    let (cx, _g) = cx();
    let (engine, seen) = hooks_on(1, LifecycleOutcome::default());
    let (outcome, event) = run(fire_lifecycle(
        &cx,
        &engine,
        HookEvent::PreToolUse,
        &payload(),
    ))
    .unwrap();
    assert!(outcome.allowed());
    let event = event.unwrap();
    assert_eq!(event.kind, EventType::HookFired);
    assert_eq!(event.run_id, "run-7");
    assert_eq!(
        Value::Object(event.payload),
        json!({"hook": "pre_tool_use", "decision": "allow"})
    );
    let context = seen.with(|s| s[0].clone());
    assert_eq!(context.point, HookEvent::PreToolUse);
    assert_eq!(context.run_id, "run-7");
    assert_eq!(context.session_id, "sess");
    assert_eq!(context.tenant_id, "ten");
    assert_eq!(context.payload, payload());
}

#[test]
fn fire_through_a_known_registry_dispatches_with_the_given_identity() {
    let (cx, _g) = cx();
    let (engine, seen) = hooks_on(1, LifecycleOutcome::default());
    let registry = engine.registry.clone().unwrap();
    let identity = LifecycleIdentity {
        run_id: "run-9".to_owned(),
        session_id: "s9".to_owned(),
        tenant_id: "t9".to_owned(),
    };
    let (outcome, event) = run(fire_lifecycle_through(
        &cx,
        registry.as_ref(),
        &identity,
        HookEvent::TurnStart,
        &payload(),
    ))
    .unwrap();
    assert!(outcome.allowed());
    let event = event.unwrap();
    assert_eq!(event.run_id, "run-9");
    assert_eq!(
        Value::Object(event.payload),
        json!({"hook": "turn_start", "decision": "allow"})
    );
    let context = seen.with(|s| s[0].clone());
    assert_eq!(
        (context.run_id, context.session_id, context.tenant_id),
        ("run-9".to_owned(), "s9".to_owned(), "t9".to_owned())
    );
    assert_eq!(context.payload, payload());
}

#[test]
fn fire_through_with_nobody_registered_allows_with_the_payload_and_no_event() {
    let (cx, _g) = cx();
    let (engine, seen) = hooks_on(0, LifecycleOutcome::default());
    let registry = engine.registry.clone().unwrap();
    let (outcome, event) = run(fire_lifecycle_through(
        &cx,
        registry.as_ref(),
        &LifecycleIdentity::default(),
        HookEvent::TurnStart,
        &payload(),
    ))
    .unwrap();
    assert_eq!(outcome.payload, payload());
    assert!(event.is_none());
    assert!(seen.with(|s| s.is_empty()));
}

#[test]
fn fire_reports_the_reason_and_the_decider_of_a_refusal() {
    let (cx, _g) = cx();
    let (engine, _) = hooks_on(
        2,
        LifecycleOutcome {
            verdict: LifecycleVerdict::Deny,
            reason: "no".to_owned(),
            decided_by: "guard".to_owned(),
            ..LifecycleOutcome::default()
        },
    );
    let (outcome, event) = run(fire_lifecycle(
        &cx,
        &engine,
        HookEvent::PreToolUse,
        &payload(),
    ))
    .unwrap();
    assert_eq!(outcome.verdict, LifecycleVerdict::Deny);
    assert_eq!(
        Value::Object(event.unwrap().payload),
        json!({"hook": "pre_tool_use", "decision": "deny", "reason": "no", "decided_by": "guard"})
    );
}

#[test]
fn fire_lists_the_errors_of_the_failures() {
    let (cx, _g) = cx();
    let failure = |error: &str| LifecycleFailure {
        owner: "o".to_owned(),
        point: HookEvent::PreToolUse,
        kind: RegistrationKind::Observe,
        error: error.to_owned(),
        isolated: true,
    };
    let (engine, _) = hooks_on(
        1,
        LifecycleOutcome {
            failures: vec![failure("boom"), failure("bang")],
            ..LifecycleOutcome::default()
        },
    );
    let (_, event) = run(fire_lifecycle(
        &cx,
        &engine,
        HookEvent::PreToolUse,
        &payload(),
    ))
    .unwrap();
    assert_eq!(
        Value::Object(event.unwrap().payload),
        json!({"hook": "pre_tool_use", "decision": "allow", "failures": ["boom", "bang"]})
    );
}

#[test]
fn recovery_is_unmarked_while_spans_are_off() {
    let engine = Engine::new(LoopConstants::default());
    let events = mark_intent_recovery(&engine, &IntentView::default());
    assert!(events.is_empty());
    assert!(engine.spans.with(|s| s.is_empty()));
}

#[test]
fn recovery_marks_a_tool_span_and_reports_it() {
    let engine = Engine::new(LoopConstants {
        telemetry_spans_enabled: true,
        ..LoopConstants::default()
    });
    let events = mark_intent_recovery(
        &engine,
        &IntentView {
            tool_name: "Write".to_owned(),
            operation_id: "op-9".to_owned(),
        },
    );
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventType::RecoveryMarked);
    assert_eq!(events[0].run_id, "run-7");
    assert_eq!(
        Value::Object(events[0].payload.clone()),
        json!({"name": "tool", "attributes": {"tool": "Write", "recovery": true, "intent_id": "op-9"}})
    );
    assert_eq!(engine.spans.with(|s| s.len()), 1);
}
