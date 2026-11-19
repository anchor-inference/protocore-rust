// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A snapshot's counters at the edges of the range the native engine counts
//! in: every number of every counter field is either restored and counted
//! on (the next ledger entry, the next turn) or refused at the resume with
//! nothing changed. No value reaches an arithmetic that overflows.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::query_engine::resume::{
    COUNTER_FIELDS, ResumeError, SNAPSHOT_NUMBER_LIMIT, check_counter_numbers, resume_from_snapshot,
};
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use serde_json::{Map, Value, json};

fn seamed(engine: &QueryEngine) {
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).unwrap()
}

async fn resume(engine: &QueryEngine, snapshot: &Map<String, Value>) -> Result<(), ResumeError> {
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(engine, &cx, snapshot)
        .await
        .map(|_| ())
}

/// A finished run's snapshot, with a ledger entry, a mutation delta and a
/// failed anchor, so that each kind of counter is present.
async fn base_snapshot() -> Map<String, Value> {
    let source = rig();
    seamed(&source.engine);
    source
        .llm
        .queue_response("hi there", StopReason::EndTurn, 3, 4);
    let admitted = source
        .engine
        .admit(Some(Message::text_message(MessageRole::User, "hello")))
        .unwrap();
    let (mut pull, task) = start(&source.engine, admitted);
    let _ = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    source.engine.record_tool_call("read", true);
    let mut snapshot = snapshot_of(&source.engine);
    snapshot.insert("longfile_mutation_deltas".into(), json!([1]));
    if let Some(Value::Object(compaction)) = snapshot.get_mut("compaction") {
        compaction.insert("failed_anchor_keys".into(), json!({"k": 1}));
    }
    snapshot
}

/// The JSON pointer of every number under the counter fields.
fn number_pointers(snapshot: &Map<String, Value>) -> Vec<String> {
    fn walk(value: &Value, path: String, out: &mut Vec<String>) {
        match value {
            Value::Number(_) => out.push(path),
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    walk(item, format!("{path}/{i}"), out);
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    walk(item, format!("{path}/{key}"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for field in COUNTER_FIELDS {
        if let Some(value) = snapshot.get(*field) {
            walk(value, format!("/{field}"), &mut out);
        }
    }
    out
}

fn edges() -> Vec<(&'static str, Value, bool)> {
    let limit = SNAPSHOT_NUMBER_LIMIT;
    vec![
        ("-1", json!(-1), true),
        ("0", json!(0), true),
        ("limit", json!(limit), true),
        ("-limit", json!(-limit), true),
        ("limit+1", json!(limit + 1), false),
        ("-limit-1", json!(-limit - 1), false),
        ("2**63-1", json!(i64::MAX), false),
        ("-2**63", json!(i64::MIN), false),
        ("2**63", json!(1_u64 << 63), false),
        ("2**64-1", json!(u64::MAX), false),
        ("1e300", json!(1e300), false),
        ("limit as float", json!(limit as f64), true),
    ]
}

#[tokio::test]
async fn every_counter_at_the_edges_is_counted_on_or_refused_before_any_change() {
    let base = base_snapshot().await;
    let pointers = number_pointers(&base);
    assert!(pointers.len() >= 35, "{pointers:?}");
    for pointer in &pointers {
        for (label, value, within) in edges() {
            let mut snapshot = Value::Object(base.clone());
            *snapshot.pointer_mut(pointer).unwrap() = value.clone();
            let Value::Object(snapshot) = snapshot else {
                unreachable!()
            };
            let picked_up = rig();
            seamed(&picked_up.engine);
            let before = snapshot_of(&picked_up.engine);
            let outcome = resume(&picked_up.engine, &snapshot).await;
            if !within {
                match outcome {
                    Err(ResumeError::Refused(message)) => {
                        assert!(
                            message.contains("outside the range a native engine restores"),
                            "{pointer} = {label}: {message}"
                        );
                    }
                    other => panic!("{pointer} = {label}: not refused: {other:?}"),
                }
                let mut after = snapshot_of(&picked_up.engine);
                let mut before = before.clone();
                after.remove("run_deadline_elapsed_seconds");
                before.remove("run_deadline_elapsed_seconds");
                assert_eq!(after, before, "{pointer} = {label}: the engine changed");
                continue;
            }
            if outcome.is_err() {
                // Refused for a reason of its own (a field the engine does
                // not hold): no counting follows.
                continue;
            }
            // The next steps that count on the restored values.
            picked_up.engine.record_tool_call("x", true);
            picked_up
                .llm
                .queue_response("again", StopReason::EndTurn, 5, 3);
            if let Ok(admitted) = picked_up
                .engine
                .admit(Some(Message::text_message(MessageRole::User, "go")))
            {
                let (mut pull, task) = start(&picked_up.engine, admitted);
                let _ = collect(&mut pull).await;
                assert!(task.await.is_ok(), "{pointer} = {label}: the turn panicked");
            }
            let _ = snapshot_of(&picked_up.engine);
        }
    }
}

#[test]
fn a_counter_given_as_a_string_past_the_range_is_refused_too() {
    let mut snapshot = Map::new();
    snapshot.insert("turn_count".into(), json!(SNAPSHOT_NUMBER_LIMIT));
    assert!(check_counter_numbers(&snapshot).is_ok());
    snapshot.insert("turn_count".into(), json!(SNAPSHOT_NUMBER_LIMIT + 1));
    assert!(check_counter_numbers(&snapshot).is_err());
    // A field that is not a counter carries the host's numbers as they are.
    let mut snapshot = Map::new();
    snapshot.insert("history".into(), json!([{"metadata": {"id": u64::MAX}}]));
    assert!(check_counter_numbers(&snapshot).is_ok());
}

#[tokio::test]
async fn a_string_counter_past_the_range_is_refused_at_the_resume() {
    let base = base_snapshot().await;
    for (field, text) in [
        ("turn_count", "9223372036854775807"),
        ("tool_call_ledger_seq", "9223372036854775808"),
        ("loop_guard_nudge_count", "-9007199254740992"),
    ] {
        let mut snapshot = base.clone();
        snapshot.insert(field.into(), json!(text));
        let picked_up = rig();
        seamed(&picked_up.engine);
        match resume(&picked_up.engine, &snapshot).await {
            Err(ResumeError::Refused(message)) => {
                assert!(message.contains(field), "{message}");
                assert!(message.contains("outside the range"), "{message}");
            }
            other => panic!("{field} = {text}: not refused: {other:?}"),
        }
    }
    let mut snapshot = base.clone();
    let mut usage = snapshot["usage"].as_object().cloned().unwrap();
    usage.insert("input_tokens".into(), json!("9223372036854775807"));
    snapshot.insert("usage".into(), Value::Object(usage));
    let picked_up = rig();
    seamed(&picked_up.engine);
    assert!(matches!(
        resume(&picked_up.engine, &snapshot).await,
        Err(ResumeError::Refused(_))
    ));
}
