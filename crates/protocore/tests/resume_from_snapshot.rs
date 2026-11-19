// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `resume_from_snapshot` on the native engine: a run picked up by another
//! engine snapshots as the first did; a refused snapshot changes nothing;
//! a field the native engine does not hold is refused loudly.

#[path = "integration/harness.rs"]
pub mod harness;

use harness::{collect, rig, start};
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::exec::clock::Clock;
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::runtime::live_control::QueueEntry;
use protocore::runtime::query_engine::resume::{ResumeError, resume_from_snapshot};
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

/// A snapshot without the fields that read the clock now.
fn timeless(mut snapshot: Map<String, Value>) -> Map<String, Value> {
    snapshot.remove("run_deadline_elapsed_seconds");
    snapshot
}

async fn a_finished_run() -> harness::Rig {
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
    source.engine.with_state_host(|s| {
        s.live_queues.steer = vec![QueueEntry::Dict(
            json!({"id": "s1", "kind": "steer", "text": "later"})
                .as_object()
                .cloned()
                .unwrap(),
        )];
    });
    source
}

#[tokio::test]
async fn a_resumed_engine_snapshots_as_the_engine_it_was_taken_from() {
    let source = a_finished_run().await;
    let taken = snapshot_of(&source.engine);
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken).await.unwrap();
    // The catalogue's digest is carried for the comparison of the next
    // build (`_resumed_skill_catalog_sha256`); the block itself is not, so
    // the resumed engine writes none until it builds one, as the reference.
    let mut expected = timeless(taken);
    expected.insert("skill_catalog_block_sha256".into(), Value::Null);
    assert_eq!(timeless(snapshot_of(&picked_up.engine)), expected);
    assert!(
        picked_up
            .engine
            .with_state_host(|s| s.resumed_skill_catalog_sha256.is_some())
    );
    assert_eq!(picked_up.engine.history().len(), 2);
}

#[tokio::test]
async fn a_refused_snapshot_changes_nothing() {
    let source = a_finished_run().await;
    let mut taken = snapshot_of(&source.engine);
    taken.insert("run_id".into(), Value::from("another-run"));
    let picked_up = rig();
    seamed(&picked_up.engine);
    let before = timeless(snapshot_of(&picked_up.engine));
    match resume(&picked_up.engine, &taken).await {
        Err(ResumeError::Refused(message)) => {
            assert_eq!(
                message,
                "snapshot run identity does not match engine: 'run_id'"
            )
        }
        other => panic!("not refused: {other:?}"),
    }
    assert_eq!(timeless(snapshot_of(&picked_up.engine)), before);
}

#[tokio::test]
async fn the_heartbeat_stamp_travels_and_comes_back() {
    let source = a_finished_run().await;
    let mut taken = snapshot_of(&source.engine);
    taken.insert("last_heartbeat_ms".into(), json!(1_700_000_000_000_i64));
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken)
        .await
        .expect("a snapshot carrying a heartbeat stamp resumes");
    assert_eq!(
        snapshot_of(&picked_up.engine)["last_heartbeat_ms"],
        json!(1_700_000_000_000_i64)
    );
    // `int(...)` of what the snapshot carried (`query_engine.py:3819`).
    taken.insert("last_heartbeat_ms".into(), json!(1.5));
    let again = rig();
    seamed(&again.engine);
    resume(&again.engine, &taken).await.expect("resumes");
    assert_eq!(snapshot_of(&again.engine)["last_heartbeat_ms"], json!(1));
}

#[tokio::test]
async fn the_runs_records_travel_and_come_back_as_records() {
    let source = a_finished_run().await;
    let mut taken = snapshot_of(&source.engine);
    let records = json!({
        "active_rule_paths": ["docs/AGENTS.md", 7],
        "discovered_rules": [{"path": "docs/AGENTS.md", "body": "be brief"}, "skipped"],
        "session_grants": [{"kind": "program", "value": "git"}, {"kind": "nonsense", "value": "x"}],
        "profile_audit": [{"actor": "user", "profile": "careful"}],
        "spans": [{"name": "tool", "attributes": {"recovery": true}}, {"name": "bare"}],
        "usage_rows": [{"seq": 1, "kind": "inference", "run_id": "r", "input_tokens": "3",
                        "output_tokens": 2.9, "success": 0}],
        "lanes": [{"lane_id": "main", "cursor": 2, "model": "m", "toolset": ["Read"],
                   "locked_by": null, "diverged": 1}],
    });
    for (key, value) in records.as_object().unwrap() {
        taken.insert(key.clone(), value.clone());
    }
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken).await.unwrap();
    let back = snapshot_of(&picked_up.engine);
    assert_eq!(back["active_rule_paths"], json!(["docs/AGENTS.md"]));
    assert_eq!(
        back["discovered_rules"],
        json!([{"path": "docs/AGENTS.md", "body": "be brief", "origin": "workspace"}])
    );
    assert_eq!(
        back["session_grants"],
        json!([{"kind": "program", "value": "git"}, {"kind": "exact", "value": "x"}])
    );
    assert_eq!(back["profile_audit"], records["profile_audit"]);
    assert_eq!(
        back["spans"],
        json!([
            {"name": "tool", "attributes": {"recovery": true}},
            {"name": "bare", "attributes": {}},
        ])
    );
    assert_eq!(
        back["usage_rows"],
        json!([{"seq": 1, "kind": "inference", "run_id": "r", "operation_id": null,
                "input_tokens": 3, "output_tokens": 2, "success": false}])
    );
    assert_eq!(
        back["lanes"],
        json!([{"lane_id": "main", "cursor": 2, "model": "m", "toolset": ["Read"],
                "locked_by": null, "diverged": true}])
    );
}

/// A clock that stands still.
struct Still {
    monotonic: f64,
    time: f64,
}

impl Clock for Still {
    fn monotonic(&self) -> f64 {
        self.monotonic
    }
    fn time(&self) -> f64 {
        self.time
    }
}

/// The run start is re-anchored on the engine's clock, which a test sets to
/// stand in for patching `time.time` / `time.monotonic` (the substitute of
/// the resume cases of `test_terminal_finalize.py`): 200 s of wall time
/// since the snapshot on a process with 50 s of uptime puts the start at
/// -150 on the monotonic base, and a start of zero stays the unstamped
/// sentinel.
#[tokio::test]
async fn a_resume_re_anchors_the_run_start_on_the_engines_clock() {
    let source = a_finished_run().await;
    for (epoch, anchor) in [(800.0, -150.0), (1_000.0, 50.0), (0.0, 0.0)] {
        let mut taken = timeless(snapshot_of(&source.engine));
        taken.insert("run_started_epoch".into(), json!(epoch));
        let picked_up = rig();
        seamed(&picked_up.engine);
        picked_up.engine.set_clock(Box::new(Still {
            monotonic: 50.0,
            time: 1_000.0,
        }));
        resume(&picked_up.engine, &taken).await.unwrap();
        let started = picked_up
            .engine
            .with_state_host(|s| s.run_started_monotonic);
        assert_eq!(started, anchor, "epoch {epoch}");
    }
}

#[tokio::test]
async fn a_demotion_without_a_chain_is_refused_and_a_missing_ledger_too() {
    let source = a_finished_run().await;
    let mut taken = snapshot_of(&source.engine);
    taken.insert("provider_chain_advances".into(), json!(1));
    let picked_up = rig();
    seamed(&picked_up.engine);
    assert!(matches!(
        resume(&picked_up.engine, &taken).await,
        Err(ResumeError::Refused(m)) if m.contains("no provider chain")
    ));
    let mut taken = snapshot_of(&source.engine);
    taken.remove("run_scoped_state");
    assert!(matches!(
        resume(&picked_up.engine, &taken).await,
        Err(ResumeError::Refused(m)) if m.contains("run_work_ledger")
    ));
}

#[tokio::test]
async fn every_key_of_the_snapshot_is_restored_refused_or_named_as_derived() {
    use protocore::runtime::query_engine::resume::{
        IDENTITY_FIELDS, NOT_RESTORED_FIELDS, REQUIRED_CONTINUITY_FIELDS, RESTORED_FIELDS,
        unheld_fields,
    };
    let source = a_finished_run().await;
    let taken = snapshot_of(&source.engine);
    let unheld: Vec<&str> = unheld_fields().into_iter().map(|(k, _)| k).collect();
    let unaccounted: Vec<&String> = taken
        .keys()
        .filter(|key| {
            let key = key.as_str();
            !(RESTORED_FIELDS.contains(&key)
                || IDENTITY_FIELDS.contains(&key)
                || REQUIRED_CONTINUITY_FIELDS.contains(&key)
                || NOT_RESTORED_FIELDS.contains(&key)
                || unheld.contains(&key))
        })
        .collect();
    assert!(
        unaccounted.is_empty(),
        "keys no resume accounts for: {unaccounted:?}"
    );
}

#[tokio::test]
async fn the_discovered_tools_travel_row_for_row() {
    use protocore::runtime::context::manager::RestoreRow;
    let source = a_finished_run().await;
    source.engine.context_manager().restore_discovered_tools(
        &[
            RestoreRow::Name("Read".into()),
            RestoreRow::Row {
                name: Some("Grep".into()),
                last_used: Some(7),
                group: Some("search".into()),
                called: Some(false),
            },
        ],
        false,
    );
    let taken = snapshot_of(&source.engine);
    assert_eq!(
        taken["discovered_tools"],
        json!([
            {"name": "Read", "last_used": 1, "called": true},
            {"name": "Grep", "last_used": 7, "called": false, "group": "search"},
        ])
    );
    let picked_up = rig();
    seamed(&picked_up.engine);
    picked_up
        .engine
        .context_manager()
        .restore_discovered_tools(&[RestoreRow::Name("Stale".into())], false);
    resume(&picked_up.engine, &taken).await.unwrap();
    assert_eq!(
        snapshot_of(&picked_up.engine)["discovered_tools"],
        taken["discovered_tools"],
        "the snapshot replaces what the engine had loaded"
    );
}

/// The breaker and the self-verify latch of a run, as their slots hold
/// them after a tripped streak and one corrective self-verify turn.
fn breaker_and_self_verify(engine: &QueryEngine) {
    use protocore::runtime::query::dispatch::RoundState;
    use protocore::runtime::query::terminal::SelfVerifyState;
    let slots = engine.slots();
    slots.with_unwitnessed(|s: &mut SelfVerifyState| {
        s.used = true;
        s.extra_turns_used = 1;
    });
    slots.with_unwitnessed(|s: &mut RoundState| {
        s.circuit_breaker_notified_tools = ["Bash".to_string(), "Read".to_string()].into();
        s.circuit_breaker_streak =
            json!({"tool_name": "Bash", "error_class": "Timeout", "count": 2})
                .as_object()
                .cloned();
    });
}

#[tokio::test]
async fn the_snapshot_carries_the_live_breaker_and_self_verify_state() {
    let source = a_finished_run().await;
    breaker_and_self_verify(&source.engine);
    let taken = snapshot_of(&source.engine);
    assert_eq!(taken["pre_terminal_self_verify_used"], json!(true));
    assert_eq!(taken["self_verify_extra_turns_used"], json!(1));
    assert_eq!(
        taken["circuit_breaker_notified_tools"],
        json!(["Bash", "Read"])
    );
    assert_eq!(
        taken["circuit_breaker_streak"],
        json!({"tool_name": "Bash", "error_class": "Timeout", "count": 2})
    );
}

#[tokio::test]
async fn a_resumed_run_keeps_its_breaker_and_does_not_verify_again() {
    use protocore::runtime::query::dispatch::RoundState;
    use protocore::runtime::query::terminal::SelfVerifyState;
    let source = a_finished_run().await;
    breaker_and_self_verify(&source.engine);
    let taken = snapshot_of(&source.engine);
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken).await.unwrap();
    let slots = picked_up.engine.slots();
    // The one corrective turn is spent: a second self-verify does not fire.
    assert_eq!(
        slots.with_unwitnessed(
            |s: &mut protocore::runtime::query::terminal::SelfVerifyState| s.clone()
        ),
        SelfVerifyState {
            used: true,
            extra_turns_used: 1,
            ..SelfVerifyState::default()
        }
    );
    let (notified, streak) = slots.with_unwitnessed(|s: &mut RoundState| {
        (
            s.circuit_breaker_notified_tools.clone(),
            s.circuit_breaker_streak.clone(),
        )
    });
    assert_eq!(notified, ["Bash".to_string(), "Read".to_string()].into());
    assert_eq!(
        streak.map(Value::Object),
        Some(json!({"tool_name": "Bash", "error_class": "Timeout", "count": 2}))
    );
    let mut expected = timeless(taken);
    expected.insert("skill_catalog_block_sha256".into(), Value::Null);
    assert_eq!(timeless(snapshot_of(&picked_up.engine)), expected);
}

#[tokio::test]
async fn a_malformed_breaker_streak_resumes_as_none_and_non_strings_are_dropped() {
    use protocore::runtime::query::dispatch::RoundState;
    let source = a_finished_run().await;
    let picked_up = rig();
    seamed(&picked_up.engine);
    for streak in [
        json!({"tool_name": "Bash", "error_class": "Timeout", "count": true}),
        json!({"tool_name": "Bash", "error_class": "Timeout", "count": -1}),
        json!({"tool_name": "Bash", "error_class": "Timeout", "count": 1.0}),
        json!({"tool_name": 3, "error_class": "Timeout", "count": 1}),
        json!(["Bash"]),
    ] {
        let mut taken = snapshot_of(&source.engine);
        taken.insert("circuit_breaker_streak".into(), streak.clone());
        taken.insert(
            "circuit_breaker_notified_tools".into(),
            json!(["Bash", 7, null]),
        );
        resume(&picked_up.engine, &taken).await.unwrap();
        let (notified, kept) = picked_up
            .engine
            .slots()
            .with_unwitnessed(|s: &mut RoundState| {
                (
                    s.circuit_breaker_notified_tools.clone(),
                    s.circuit_breaker_streak.clone(),
                )
            });
        assert_eq!(kept, None, "{streak}");
        assert_eq!(notified, ["Bash".to_string()].into());
    }
}

#[tokio::test]
async fn a_stored_wait_for_nothing_is_refused_as_unwitnessed_after_the_assignments() {
    // `query_engine.py:3775-3791`: the history, the state, the turn count
    // and the interrupts are assigned, then `assert_awaiting_is_witnessed`
    // raises `UnwitnessedAwaitError`.
    let source = a_finished_run().await;
    let mut taken = snapshot_of(&source.engine);
    taken.insert("state".into(), json!("awaiting"));
    taken.insert("pending_interrupts".into(), json!([]));
    taken.insert("turn_count".into(), json!(7));
    let picked_up = rig();
    seamed(&picked_up.engine);
    match resume(&picked_up.engine, &taken).await {
        Err(ResumeError::UnwitnessedAwait(message)) => {
            assert!(message.contains("AWAITING"), "{message}")
        }
        other => panic!("not refused as an unwitnessed await: {other:?}"),
    }
    assert_eq!(picked_up.engine.history().len(), 2);
    assert_eq!(picked_up.engine.turn_count(), 7);
    assert_eq!(
        picked_up.engine.with_state_host(|s| s.state),
        protocore::runtime::loop_state::LoopState::Awaiting
    );
}

#[tokio::test]
async fn the_live_thinking_choice_travels_through_a_snapshot() {
    let source = a_finished_run().await;
    source
        .engine
        .with_state_host(|s| s.live_thinking_enabled = Some(true));
    let taken = snapshot_of(&source.engine);
    assert_eq!(taken["live_thinking_enabled"], json!(true));
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken).await.unwrap();
    assert_eq!(
        picked_up
            .engine
            .with_state_host(|s| s.live_thinking_enabled),
        Some(true)
    );
    assert!(picked_up.engine.effective_thinking_enabled());
    // `None` and an absent key restore as no choice.
    let mut cleared = taken.clone();
    cleared.insert("live_thinking_enabled".into(), Value::Null);
    resume(&picked_up.engine, &cleared).await.unwrap();
    assert_eq!(
        picked_up
            .engine
            .with_state_host(|s| s.live_thinking_enabled),
        None
    );
}

#[tokio::test]
async fn the_preserved_terminal_candidate_and_its_latches_travel_through_a_snapshot() {
    let source = a_finished_run().await;
    source.engine.slots().with_unwitnessed(
        |s: &mut protocore::runtime::query::terminal::SelfVerifyState| {
            s.pre_dispatch_used = true;
            s.candidate_reveto_used = true;
            s.candidate = json!({"tool": "Finalize", "substantive": true})
                .as_object()
                .cloned();
        },
    );
    let taken = snapshot_of(&source.engine);
    assert_eq!(taken["pre_dispatch_terminal_verify_used"], json!(true));
    assert_eq!(taken["terminal_candidate_reveto_used"], json!(true));
    assert_eq!(
        taken["terminal_candidate"],
        json!({"tool": "Finalize", "substantive": true})
    );
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken).await.unwrap();
    let restored = picked_up
        .engine
        .slots()
        .with_unwitnessed(|s: &mut protocore::runtime::query::terminal::SelfVerifyState| s.clone());
    assert!(restored.pre_dispatch_used && restored.candidate_reveto_used);
    assert_eq!(
        restored.candidate.map(serde_json::Value::Object),
        Some(json!({"tool": "Finalize", "substantive": true}))
    );
    // A candidate that is not a dict resumes as none.
    let mut odd = taken.clone();
    odd.insert("terminal_candidate".into(), json!("draft"));
    resume(&picked_up.engine, &odd).await.unwrap();
    let restored = picked_up
        .engine
        .slots()
        .with_unwitnessed(|s: &mut protocore::runtime::query::terminal::SelfVerifyState| s.clone());
    assert_eq!(restored.candidate, None);
}

#[tokio::test]
async fn a_verification_lifecycle_comes_back_and_a_foreign_one_resumes_failed() {
    let source = a_finished_run().await;
    source.engine.begin_evidence_collection("ledger-1").unwrap();
    let taken = snapshot_of(&source.engine);
    assert!(taken.contains_key("verification"));
    let picked_up = rig();
    seamed(&picked_up.engine);
    resume(&picked_up.engine, &taken).await.unwrap();
    assert_eq!(
        picked_up.engine.verification_lifecycle(),
        source.engine.verification_lifecycle()
    );

    // A ledger whose open attempt belongs to another engine of the tree: a
    // well-formed lifecycle that is not this engine's.
    let mut foreign = taken.clone();
    foreign["verification"]["ledger"]["attempt_owner"] = json!({"run_id": "a-child", "root_run_id": "r", "depth": 1, "parent_run_id": "r", "subagent_id": "sa-1"});
    let other = rig();
    seamed(&other.engine);
    resume(&other.engine, &foreign).await.unwrap();
    let lifecycle = other.engine.verification_lifecycle();
    assert_eq!(
        lifecycle.state,
        protocore::contracts::evidence::VerificationState::Failed
    );
    assert_eq!(
        lifecycle.restore_error.as_deref(),
        Some("verification snapshot run binding failed")
    );

    // A snapshot without the key resets the lifecycle.
    let mut plain = taken;
    plain.remove("verification");
    resume(&picked_up.engine, &plain).await.unwrap();
    assert_eq!(
        picked_up.engine.verification_lifecycle(),
        protocore::contracts::evidence::VerificationLifecycle::default()
    );
}
