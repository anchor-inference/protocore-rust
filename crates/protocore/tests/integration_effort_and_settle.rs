// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The turn asks the host's reasoning effort classifier once, runs at what
//! it chose and says so (`_classify_reasoning_effort`, `query.py:3098`);
//! a run with the run-settled switch on announces its settle once
//! (`_maybe_run_settled_event`, `query.py:1230`). The choice, the latches
//! and the tool-call ledger travel with the snapshot and come back on a
//! resume as the reference restores them (`query_engine.py:4125-4167`).

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::{collect, rig, start};
use protocore::contracts::reasoning_effort::EffortRequest;
use protocore::contracts::types::{Message, MessageRole, StopReason};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::{CallCx, DriveId, NativeDrive};
use protocore::ports::policy::ReasoningEffortClassifier;
use protocore::ports::{PortError, PortFuture, ready};
use protocore::runtime::events::envelope::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::{EngineSnapshot, snapshot_with};
use protocore::runtime::query_engine::{EngineSeams, QueryEngine};
use protocore::tests_support::adapters::RecordedCall;
use serde_json::{Map, Value, json};

struct Sorter {
    answer: Result<Option<String>, PortError>,
    asked: LevelLock<Vec<EffortRequest>>,
}

impl Sorter {
    fn answering(answer: Result<Option<&str>, PortError>) -> Arc<Self> {
        Arc::new(Self {
            answer: answer.map(|a| a.map(str::to_string)),
            asked: LevelLock::new(Level::Cell, Vec::new()),
        })
    }
    fn asked(&self) -> Vec<EffortRequest> {
        self.asked.with(|asked| asked.clone())
    }
}

impl ReasoningEffortClassifier for Sorter {
    fn choose_effort<'a>(
        &'a self,
        _cx: &CallCx,
        request: EffortRequest,
    ) -> PortFuture<'a, Option<String>> {
        self.asked.with(|asked| asked.push(request));
        ready(self.answer.clone())
    }
}

fn with_classifier(rig: &harness::Rig, sorter: &Arc<Sorter>) {
    let mut config = (*rig.engine.config()).clone();
    config.reasoning_effort = "medium".into();
    config.reasoning_effort_classifier = Some(sorter.clone() as Arc<dyn ReasoningEffortClassifier>);
    rig.engine.set_config(config);
}

fn with_rc(rig: &harness::Rig, key: &str, value: Value) {
    use protocore::contracts::runtime_constants::LoopConstants;
    let mut config = (*rig.engine.config()).clone();
    let mut update = Map::new();
    update.insert(key.into(), value);
    config.rc = Arc::new(LoopConstants::default().with_update(update).unwrap());
    rig.engine.set_config(config);
}

async fn turn(rig: &harness::Rig, text: &str, answer: &str) -> Vec<TurnEvent> {
    rig.llm.queue_response(answer, StopReason::EndTurn, 3, 4);
    let admitted = rig
        .engine
        .admit(Some(Message::text_message(MessageRole::User, text)))
        .unwrap();
    let (mut pull, task) = start(&rig.engine, admitted);
    let events = collect(&mut pull).await;
    task.await.unwrap().unwrap();
    events
}

/// The `reasoning_effort` of every request the provider saw.
fn efforts(rig: &harness::Rig) -> Vec<Option<String>> {
    rig.llm
        .calls()
        .into_iter()
        .map(|call| match call {
            RecordedCall::Native(request) => request
                .extra
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .map(str::to_string),
            RecordedCall::Host(_) => None,
        })
        .collect()
}

fn chosen(events: &[TurnEvent]) -> Vec<&TurnEvent> {
    events
        .iter()
        .filter(|e| {
            e.kind == EventType::StateChanged
                && e.payload.get("reason") == Some(&json!("reasoning_effort_chosen"))
        })
        .collect()
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    engine.set_seams(EngineSeams {
        snapshot: Some(EngineSnapshot::shared()),
        ..EngineSeams::default()
    });
    let (drive, _pull) = NativeDrive::open();
    let cx = engine.call_cx(drive, DriveId::next());
    snapshot_with(&cx, engine).unwrap()
}

async fn resumed_from(snapshot: &Map<String, Value>) -> QueryEngine {
    let picked_up = rig();
    let (drive, _pull) = NativeDrive::open();
    let cx = picked_up.engine.call_cx(drive, DriveId::next());
    resume_from_snapshot(&picked_up.engine, &cx, snapshot)
        .await
        .unwrap();
    picked_up.engine
}

#[tokio::test]
async fn the_turn_runs_at_the_chosen_effort_and_says_so_once() {
    let rig = rig();
    let sorter = Sorter::answering(Ok(Some("high")));
    with_classifier(&rig, &sorter);
    let events = turn(&rig, "refactor the module", "done").await;

    assert_eq!(efforts(&rig), vec![Some("high".to_string())]);
    let [announced] = chosen(&events)[..] else {
        panic!("one announcement: {events:?}")
    };
    assert_eq!(announced.payload["reasoning_effort"], json!("high"));
    assert_eq!(announced.payload["base_reasoning_effort"], json!("medium"));
    assert_eq!(announced.payload["from"], announced.payload["to"]);
    let [asked] = &sorter.asked()[..] else {
        panic!("asked once")
    };
    assert_eq!(asked.base_effort, "medium");
    assert_eq!(asked.run_id, "r");
    assert_eq!(
        asked.message.as_ref().map(|m| m.text()).as_deref(),
        Some("refactor the module")
    );
    // The announcement comes before the round's first frame.
    let at = |kind: EventType| events.iter().position(|e| e.kind == kind).unwrap();
    assert!(
        events
            .iter()
            .position(|e| std::ptr::eq(e, announced))
            .unwrap()
            < at(EventType::MessageStart)
    );
}

#[tokio::test]
async fn no_opinion_an_unknown_effort_and_a_failure_keep_the_configured_effort() {
    for answer in [
        Ok(None),
        Ok(Some("turbo")),
        Err(PortError::exception(
            [
                "builtins.TimeoutError",
                "builtins.OSError",
                "builtins.Exception",
            ],
            "the small model did not answer",
        )),
    ] {
        let rig = rig();
        let sorter = Sorter::answering(answer);
        with_classifier(&rig, &sorter);
        let events = turn(&rig, "hello", "done").await;
        assert_eq!(efforts(&rig), vec![Some("medium".to_string())]);
        assert!(chosen(&events).is_empty());
        assert_eq!(sorter.asked().len(), 1);
        assert_eq!(rig.engine.state().as_str(), "completed");
    }
}

#[tokio::test]
async fn a_live_effort_wins_and_the_classifier_is_not_asked() {
    let rig = rig();
    let sorter = Sorter::answering(Ok(Some("low")));
    with_classifier(&rig, &sorter);
    rig.engine
        .with_state_host(|s| s.live_reasoning_effort = Some("xhigh".into()));
    turn(&rig, "hello", "done").await;
    assert!(sorter.asked().is_empty());
    assert_eq!(efforts(&rig), vec![Some("xhigh".to_string())]);
}

#[tokio::test]
async fn a_re_armed_engine_asks_again_and_keeps_the_live_effort() {
    let rig = rig();
    let sorter = Sorter::answering(Ok(Some("high")));
    with_classifier(&rig, &sorter);
    turn(&rig, "refactor", "done").await;
    rig.engine.rearm().unwrap();
    let (classified, flag) = rig.engine.with_state_host(|s| {
        (
            s.classified_reasoning_effort.clone(),
            s.reasoning_effort_classified,
        )
    });
    assert_eq!((classified, flag), (None, false));
    turn(&rig, "thanks", "you are welcome").await;
    assert_eq!(sorter.asked().len(), 2);
}

#[tokio::test]
async fn the_choice_travels_with_the_snapshot_and_comes_back_on_a_resume() {
    let rig = rig();
    let sorter = Sorter::answering(Ok(Some("high")));
    with_classifier(&rig, &sorter);
    turn(&rig, "refactor", "done").await;
    let taken = snapshot_of(&rig.engine);
    assert_eq!(taken["classified_reasoning_effort"], json!("high"));
    assert_eq!(taken["reasoning_effort_classified"], json!(true));
    assert_eq!(taken["live_reasoning_effort"], Value::Null);

    let picked_up = resumed_from(&taken).await;
    assert_eq!(picked_up.effective_reasoning_effort(), "high");
    assert_eq!(
        picked_up.with_state_host(|s| s.reasoning_effort_classified),
        true
    );
    let again = snapshot_of(&picked_up);
    for key in [
        "classified_reasoning_effort",
        "reasoning_effort_classified",
        "live_reasoning_effort",
    ] {
        assert_eq!(again[key], taken[key], "{key}");
    }
}

#[tokio::test]
async fn a_classified_effort_the_core_does_not_know_is_dropped_on_a_resume() {
    let rig = rig();
    turn(&rig, "hello", "done").await;
    let mut taken = snapshot_of(&rig.engine);
    taken.insert("classified_reasoning_effort".into(), json!("turbo"));
    taken.insert("live_reasoning_effort".into(), json!("anything"));
    // `is True`: a truthy value that is not `True` leaves the flag down.
    taken.insert("reasoning_effort_classified".into(), json!(1));
    let picked_up = resumed_from(&taken).await;
    let (live, classified, flag) = picked_up.with_state_host(|s| {
        (
            s.live_reasoning_effort.clone(),
            s.classified_reasoning_effort.clone(),
            s.reasoning_effort_classified,
        )
    });
    assert_eq!(live.as_deref(), Some("anything"));
    assert_eq!(classified, None);
    assert!(!flag);
}

#[tokio::test]
async fn the_settle_is_announced_once_when_the_switch_is_on() {
    let rig = rig();
    with_rc(&rig, "run_settled_enabled", json!(true));
    let events = turn(&rig, "hello", "hi there").await;
    let settled: Vec<&TurnEvent> = events
        .iter()
        .filter(|e| e.kind == EventType::RunSettled)
        .collect();
    let [settled] = settled[..] else {
        panic!("one settle: {events:?}")
    };
    // As the pin emits it: settled after the stop, while
    // the engine is still running - the transition to COMPLETED follows it.
    assert_eq!(settled.payload["phase_was"], json!("running"));
    assert_eq!(settled.payload["will_continue"], json!(false));
    assert_eq!(settled.payload["has_final_answer"], json!(true));
    assert_eq!(settled.payload["tool_calls"], json!([]));
    assert_eq!(settled.payload["tool_calls_truncated"], json!(false));
    assert_eq!(
        harness::kinds(&events),
        vec![
            "state_changed",
            "hook_fired",
            "message_start",
            "tool_surface_advertised",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_stop",
            "run_settled",
        ]
    );
    assert_eq!(snapshot_of(&rig.engine)["run_settled_emitted"], json!(true));
}

#[tokio::test]
async fn without_the_switch_there_is_no_settle() {
    let rig = rig();
    let events = turn(&rig, "hello", "hi there").await;
    assert!(!events.iter().any(|e| e.kind == EventType::RunSettled));
    assert_eq!(
        snapshot_of(&rig.engine)["run_settled_emitted"],
        json!(false)
    );
}

#[tokio::test]
async fn the_ledger_keeps_its_head_and_its_ordinal_and_survives_a_resume() {
    let rig = rig();
    with_rc(&rig, "run_tool_call_ledger_max_entries", json!(2));
    rig.engine.record_tool_call("Read", true);
    rig.engine.record_tool_call("Edit", false);
    rig.engine.record_tool_call("Bash", true);
    assert_eq!(
        Value::Array(
            rig.engine
                .tool_call_ledger()
                .into_iter()
                .map(Value::Object)
                .collect()
        ),
        json!([
            {"seq": 1, "name": "Read", "ok": true},
            {"seq": 2, "name": "Edit", "ok": false},
        ])
    );
    assert!(rig.engine.tool_call_ledger_truncated());
    turn(&rig, "hello", "done").await;
    let taken = snapshot_of(&rig.engine);
    assert_eq!(taken["tool_call_ledger_seq"], json!(3));
    assert_eq!(taken["tool_call_ledger_truncated"], json!(true));

    let picked_up = resumed_from(&taken).await;
    assert_eq!(picked_up.tool_call_ledger(), rig.engine.tool_call_ledger());
    assert!(picked_up.tool_call_ledger_truncated());
    assert_eq!(picked_up.with_state_host(|s| s.tool_call_ledger_seq), 3);
}

#[tokio::test]
async fn a_restored_ledger_is_read_as_the_reference_reads_it() {
    let rig = rig();
    turn(&rig, "hello", "done").await;
    let mut taken = snapshot_of(&rig.engine);
    taken.insert(
        "tool_call_ledger".into(),
        json!([{"seq": "4", "name": 7, "ok": 1, "extra": "dropped"}, "not a dict", {}]),
    );
    // No ordinal recorded: the number of entries restored.
    taken.remove("tool_call_ledger_seq");
    let picked_up = resumed_from(&taken).await;
    assert_eq!(
        Value::Array(
            picked_up
                .tool_call_ledger()
                .into_iter()
                .map(Value::Object)
                .collect()
        ),
        json!([
            {"seq": 4, "name": "7", "ok": true},
            {"seq": 0, "name": "", "ok": false},
        ])
    );
    assert_eq!(picked_up.with_state_host(|s| s.tool_call_ledger_seq), 2);
}
